use super::*;
use serde_json::json;

#[test]
fn rejects_new_downward_edges_and_disallowed_peers() -> Result<()> {
    let allowed = arch::edges(&read("docs/architecture-audit/rust-edges.tsv")?)?;
    for (from, to) in [
        ("coop-server", "coop-ffi-desktop-os"),
        ("coop-server", "coop-contracts"),
        ("coop-server-runtime", "coop-preview-engine"),
        ("coop-orchestrator", "coop-mcp"),
        ("coop-sqlite", "coop-server"),
        ("coop-primitives", "tokio"),
        ("coop-server-gateway", "xtask"),
    ] {
        assert!(
            arch::dependency(&allowed, from, &json!({"name":to})).is_err(),
            "{from} -> {to}"
        );
    }
    for (from, to) in [
        ("coop-server", "coop-server-runtime"),
        ("coop-provider-acp", "coop-provider-core"),
        ("coop-contracts", "coop-primitives"),
    ] {
        arch::dependency(&allowed, from, &json!({"name":to}))?;
    }
    assert!(
        arch::dependency(
            &allowed,
            "coop-server",
            &json!({"name":"coop-mcp","kind":"build"})
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn rejects_indirect_headless_gui_dependency() {
    let graph = [
        ("coop-server".to_owned(), "coop-mcp".to_owned()),
        ("coop-mcp".to_owned(), "wry".to_owned()),
    ]
    .into_iter()
    .collect();
    assert!(arch::headless(&graph).is_err());
}

#[test]
fn rejects_upward_edge_even_in_edited_baseline() {
    let data = "source\tlayer\tdependency\tdependency_layer\tsection\tmanifest\ncoop-sqlite\tL1\tcoop-server\tL4\tdependencies\tcore/crates/coop-sqlite/Cargo.toml";
    assert!(arch::edges(data).is_err());
}

#[test]
fn checks_names_not_only_counts() {
    assert!(contracts::compare("ws", ["a", "b"], ["b", "c"]).is_err());
    assert!(contracts::compare("ws", ["a", "b"], ["a", "b", "b"]).is_err());
    assert!(contracts::compare("ws", ["a", "a"], ["a"]).is_err());
}

#[test]
fn routes_preserve_verbs_and_ignore_comment() -> Result<()> {
    let source = r#"
    // .route("/gone", get(old))
    .route(
        "/api/attachments/upload/{token}",
        post(upload).put(upload),
    )
    .route(MOBILE_PATH, get(mobile))
    .fallback(spa_fallback_handler)"#;
    let actual = contracts::routes(source, r#"pub const MOBILE_PATH: &str = "/mobile";"#)?;
    contracts::compare(
        "http",
        [
            "POST /api/attachments/upload/:token",
            "PUT /api/attachments/upload/:token",
            "GET /mobile",
            "GET *",
        ],
        actual,
    )
}

#[test]
fn package_rejects_wrong_path_and_length() -> Result<()> {
    let path = root().join("core/xtask/src/tests.rs");
    let len = path.metadata()?.len();
    package::artifact(&path, &json!({"path":path,"size_bytes":len}))?;
    package::artifact(&path, &json!({"path":"tests.rs","size_bytes":len}))?;
    assert!(package::artifact(&path, &json!({"path":"other/tests.rs","size_bytes":len})).is_err());
    assert!(package::artifact(&path, &json!({"path":"../tests.rs","size_bytes":len})).is_err());
    assert!(
        package::artifact(
            &path,
            &json!({"path":path,"size_bytes":len,"sha256":"0".repeat(64)})
        )
        .is_err()
    );
    assert!(package::artifact(&path, &json!({"path":path,"size_bytes":len+1})).is_err());
    Ok(())
}

#[test]
fn arch_hygiene_strip_production_after_test_items() -> Result<()> {
    for item in [
        "mod tests;",
        "#[path=\"a.rs\"] mod tests;",
        "fn sample() { let x = '{'; }",
        "mod tests { /* } /* { */ */ fn a(){} // }\n }",
        "mod tests { #[cfg(test)] fn f() { let x = r##\"\\\" }\"##; } }",
        "fn sample_escape() -> [u8; 4] { let c = '\\''; [0; 4] }",
    ] {
        let src = format!("#[cfg(test)] {item}\nfn prod() {{ todo!() }}");
        let stripped = arch_lex::strip_rust_cfg_test(&src)?;
        assert_eq!(stripped.trim(), "fn prod() { todo!() }", "item={item}");
    }
    let standalone = "#[allow(clippy::unwrap_used)]\n#[test]\nfn t() -> [u8; 2] { let _ = 1; [0; 2] }\nfn keep() {}";
    assert_eq!(arch_lex::strip_rust_cfg_test(standalone)?.trim(), "fn keep() {}");
    let tokio_test = "#[tokio::test(flavor = \"multi_thread\")]\nasync fn t() { dbg!(1); }\nfn keep() {}";
    assert_eq!(arch_lex::strip_rust_cfg_test(tokio_test)?.trim(), "fn keep() {}");
    Ok(())
}

#[test]
fn arch_hygiene_marker_in_comment_is_inert() -> Result<()> {
    let text = "// #[cfg(test)]\nfn prod() { todo!() }";
    assert_eq!(arch_lex::strip_rust_cfg_test(text)?, text);
    Ok(())
}

#[test]
fn arch_hygiene_detects_slop_allow_bypass_and_l0_io() -> Result<()> {
    let pats = arch_hygiene::HygienePatterns::compile()?;
    let bad = "use std::fs;\n#[allow(dead_code, clippy::unwrap_used)]\nfn f() { dbg!(1); todo!(); unimplemented!(); // TODO fix\n }";
    let errs = arch_hygiene::check_production_code("core/crates/coop-primitives/src/x.rs", bad, true, &pats)?;
    assert!(errs.iter().any(|e| e.contains("std::fs")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("unwrap_used")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("dbg!()")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("todo!()")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("unimplemented!()")), "{errs:?}");
    assert!(errs.iter().any(|e| e.contains("// TODO")), "{errs:?}");
    let clean = "/// never use std::fs or todo!()\nfn ok() -> &'static str { \"#[allow(clippy::unwrap_used)] // TODO // mock\" }\n#[test]\nfn t() { dbg!(1); }";
    let clean_errs = arch_hygiene::check_production_code("core/crates/coop-primitives/src/ok.rs", clean, true, &pats)?;
    assert!(clean_errs.is_empty(), "{clean_errs:?}");
    let cpp_mock = "int x = 1; // mock placeholder\nconst char* s = \"// TODO\";";
    let cpp_errs = arch_hygiene::check_production_code("native-cpp/os-capture/src/a.inc", cpp_mock, false, &pats)?;
    assert_eq!(cpp_errs.len(), 1, "{cpp_errs:?}");
    assert!(cpp_errs[0].contains("// mock"), "{cpp_errs:?}");
    let bad_cpp = "extern \"C\" int leaky(void) { return 0; }\nextern \"C\" int safe(void) noexcept { return 0; }";
    let ffi_errs = arch_hygiene::check_cpp_abi_noexcept("native-cpp/a.cpp", bad_cpp, &pats);
    assert_eq!(ffi_errs.len(), 1, "{ffi_errs:?}");
    assert!(ffi_errs[0].contains("noexcept"), "{ffi_errs:?}");
    let bad_sleep = "std::thread::sleep(d);\n// sleep-ok: child lifetime\nstd::thread::sleep(d);";
    let sleep_errs = arch_hygiene::check_rust_test_sleeps("core/crates/x/tests/t.rs", bad_sleep, &pats);
    assert_eq!(sleep_errs.len(), 1, "{sleep_errs:?}");
    assert!(sleep_errs[0].contains("sleep-ok:"), "{sleep_errs:?}");
    Ok(())
}

#[test]
fn header_inventory_is_rejected_but_design_notes_are_not() -> Result<()> {
    let patterns = arch_hygiene::HygienePatterns::compile()?;
    let diagnostics = arch_hygiene::check_production_code(
        "core/example.rs", "//! @public-surface One, Two\n//! Keep the lock until commit.", true, &patterns,
    )?;
    assert_eq!(diagnostics.len(), 1);
    assert!(diagnostics[0].contains("example.rs:1") && diagnostics[0].contains("remove"));
    Ok(())
}

#[test]
fn contracts_gen_screaming_snake_and_parity() -> Result<()> {
    for (input, expected) in [
        ("agentSessions.import", "AGENT_SESSIONS_IMPORT"),
        ("git.createPR", "GIT_CREATE_PR"),
        ("2fa.verify", "_2FA_VERIFY"),
        ("__HTTPServer.v2XLMode", "HTTP_SERVER_V2_XL_MODE"),
        ("-A...B_1-", "A_B_1"),
        ("API节点Status", "API_STATUS"),
        ("...", ""),
    ] {
        assert_eq!(contracts_gen::to_screaming_snake(input), expected);
    }
    contracts_gen::run(true)?;
    Ok(())
}

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn create(label: &str) -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = env::temp_dir().join(format!("xtask-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read_tar_zst_entries(path: &Path) -> Result<std::collections::BTreeMap<String, (Vec<u8>, u32)>> {
    let raw = zstd::stream::decode_all(std::io::Cursor::new(fs::read(path)?))?;
    let mut archive = tar::Archive::new(std::io::Cursor::new(raw));
    let mut map = std::collections::BTreeMap::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.to_string_lossy().replace('\\', "/");
        let mode = entry.header().mode()?;
        let mut data = vec![];
        std::io::Read::read_to_end(&mut entry, &mut data)?;
        map.insert(name, (data, mode));
    }
    Ok(map)
}

#[test]
fn cef_package_signed_and_runtime_whitelist() -> Result<()> {
    use base64::Engine;
    let tmp = TempDir::create("cef")?;
    let sidecar = tmp.0.join("sidecar");
    fs::write(&sidecar, b"test executable")?;
    let out_dir = tmp.0.join("out");
    let seed_hex = "11".repeat(32);
    let args = cef_package_cli::parse_args(&[
        "--binary".into(), sidecar.to_string_lossy().into_owned(),
        "--out-dir".into(), out_dir.to_string_lossy().into_owned(),
        "--os".into(), "windows".into(), "--arch".into(), "x86_64".into(),
        "--entry-binary".into(), "nested/app".into(),
        "--download-url".into(), "https://example.org/archive".into(),
        "--signing-seed-hex".into(), seed_hex.clone(), "--json".into(),
    ])?.ok_or_else(|| Error::Check("unexpected help".into()))?;
    let summary = cef_package::package(&args)?;
    let manifest_bytes = fs::read(summary["manifest_path"].as_str().unwrap_or_default())?;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)?;
    assert_eq!(manifest["runtime_mode"], "standalone-sidecar");
    let mut reuse = cef_package_cli::parse_args(&[
        "--reuse-existing-archive".into(), "--out-dir".into(), out_dir.to_string_lossy().into_owned(),
        "--os".into(), "windows".into(), "--arch".into(), "x86_64".into(),
        "--entry-binary".into(), "nested/app".into(),
        "--download-url".into(), "https://example.org/archive".into(),
        "--signing-seed-hex".into(), seed_hex.clone(), "--json".into(),
    ])?.ok_or_else(|| Error::Check("unexpected help".into()))?;
    let reused = cef_package::package(&reuse)?;
    assert_eq!(fs::read(reused["manifest_path"].as_str().unwrap_or_default())?, manifest_bytes);
    assert_eq!(manifest["archive_sha256"], summary["archive_sha256"]);
    assert_eq!(manifest["download_urls"], json!(["https://example.org/archive"]));
    let sig_b64 = fs::read_to_string(summary["signature_path"].as_str().unwrap_or_default())?;
    let sig_raw: [u8; 64] = base64::engine::general_purpose::STANDARD
        .decode(sig_b64.trim()).map_err(|e| Error::Check(e.to_string()))?
        .try_into().map_err(|_| Error::Check("bad sig len".into()))?;
    let pub_raw: [u8; 32] = tar_zst::hex_decode(summary["public_key_hex"].as_str().unwrap_or_default())?
        .try_into().map_err(|_| Error::Check("bad pub len".into()))?;
    let vk = ed25519_dalek::VerifyingKey::from_bytes(&pub_raw).map_err(|e| Error::Check(e.to_string()))?;
    vk.verify_strict(&manifest_bytes, &ed25519_dalek::Signature::from_bytes(&sig_raw))
        .map_err(|e| Error::Check(e.to_string()))?;

    let sdk = tmp.0.join("sdk");
    fs::create_dir_all(sdk.join("Release"))?;
    fs::create_dir_all(sdk.join("Resources/locales"))?;
    for n in ["libcef.dll", "chrome_elf.dll", "d3dcompiler_47.dll", "libEGL.dll", "libGLESv2.dll",
              "vk_swiftshader.dll", "vk_swiftshader_icd.json", "v8_context_snapshot.bin"] {
        fs::write(sdk.join("Release").join(n), n.as_bytes())?;
    }
    for n in ["icudtl.dat", "resources.pak", "chrome_100_percent.pak", "chrome_200_percent.pak",
              "locales/en-US.pak", "locales/zh-CN.pak"] {
        fs::write(sdk.join("Resources").join(n), n.as_bytes())?;
    }
    fs::write(sdk.join("unrelated.txt"), b"nope")?;
    let sdk_args = cef_package_cli::parse_args(&[
        "--binary".into(), sidecar.to_string_lossy().into_owned(),
        "--cef-runtime-dir".into(), sdk.to_string_lossy().into_owned(),
        "--out-dir".into(), out_dir.to_string_lossy().into_owned(),
        "--os".into(), "windows".into(), "--arch".into(), "x86_64".into(),
        "--entry-binary".into(), "nested/app".into(), "--signing-seed-hex".into(), seed_hex,
    ])?.ok_or_else(|| Error::Check("unexpected help".into()))?;
    let sdk_summary = cef_package::package(&sdk_args)?;
    let entries = read_tar_zst_entries(Path::new(sdk_summary["archive_path"].as_str().unwrap_or_default()))?;
    assert_eq!(entries.get("nested/app").map(|(_, m)| *m), Some(0o755));
    assert!(entries.contains_key("nested/libcef.dll") && !entries.contains_key("nested/unrelated.txt"));
    let full = cef_package::package(&reuse)?;
    let full_manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(full["manifest_path"].as_str().unwrap_or_default())?,
    )?;
    assert_eq!(full_manifest["runtime_mode"], "full-cef-sdk");
    reuse.entry_binary = Some("missing".into());
    assert!(cef_package::package(&reuse).is_err());
    fs::remove_file(sdk.join("Release/libEGL.dll"))?;
    assert!(cef_package::package(&sdk_args).is_err());
    Ok(())
}

#[test]
fn linux_release_is_deterministic_with_exact_modes() -> Result<()> {
    let tmp = TempDir::create("linux-rel")?;
    let stub = tmp.0.join("coop-server");
    fs::write(&stub, [b"\x7fELF".as_slice(), &[0_u8; 64]].concat())?;
    let service = root().join("packaging/linux/coop-server.service");
    let out1 = tmp.0.join("a.tar.zst");
    let out2 = tmp.0.join("b.tar.zst");
    let m1 = linux_release::build_linux_tar_zst(&stub, &out1, &service, 10)?;
    let m2 = linux_release::build_linux_tar_zst(&stub, &out2, &service, 10)?;
    assert_eq!(m1["sha256"], m2["sha256"]);
    let entries = read_tar_zst_entries(&out1)?;
    assert_eq!(entries.get("bin/coop-server").map(|(_, m)| *m), Some(0o755));
    assert_eq!(entries.get("share/systemd/user/coop-server.service").map(|(_, m)| *m), Some(0o644));
    for name in ["LICENSE", "THIRD-PARTY-NOTICES.txt", "third-party-licenses/native.txt"] {
        assert_eq!(entries.get(name).map(|(data, mode)| (data.len(), *mode)),
            Some((fs::read(root().join(name))?.len(), 0o644)));
    }
    assert_eq!(entries.get("README.txt").map(|(_, m)| *m), Some(0o644));
    Ok(())
}

fn build_synthetic_elf64(
    e_type: u16,
    e_machine: u16,
    phdrs: &[(u32, u64, u64)],
    payload: &[u8],
) -> Vec<u8> {
    let phoff = 64usize;
    let phentsize = 56usize;
    let mut buf = vec![0u8; phoff + phdrs.len() * phentsize];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELFCLASS64
    buf[5] = 1; // ELFDATA2LSB
    buf[6] = 1; // EV_CURRENT
    buf[16..18].copy_from_slice(&e_type.to_le_bytes());
    buf[18..20].copy_from_slice(&e_machine.to_le_bytes());
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[32..40].copy_from_slice(&(phoff as u64).to_le_bytes());
    buf[54..56].copy_from_slice(&(phentsize as u16).to_le_bytes());
    buf[56..58].copy_from_slice(&(phdrs.len() as u16).to_le_bytes());
    for (idx, &(p_type, p_offset, p_filesz)) in phdrs.iter().enumerate() {
        let base = phoff + idx * phentsize;
        buf[base..base + 4].copy_from_slice(&p_type.to_le_bytes());
        buf[base + 8..base + 16].copy_from_slice(&p_offset.to_le_bytes());
        buf[base + 32..base + 40].copy_from_slice(&p_filesz.to_le_bytes());
    }
    buf.extend_from_slice(payload);
    buf
}

#[test]
fn linux_payload_verifies_static_elf64_and_rejects_violations() -> Result<()> {
    let valid_exec = build_synthetic_elf64(2, 62, &[(1, 0, 120)], b"coop-server-static");
    let report = linux_payload::verify_elf_bytes(&valid_exec, "valid-exec")?;
    assert_eq!(report["elf_type"], "ET_EXEC");
    assert_eq!(report["static_musl_verified"], true);

    let dyn_null = [0u8; 16];
    let pie_off = (64 + 2 * 56) as u64;
    let valid_pie = build_synthetic_elf64(3, 62, &[(1, 0, pie_off), (2, pie_off, 16)], &dyn_null);
    assert_eq!(linux_payload::verify_elf_bytes(&valid_pie, "valid-pie")?["elf_type"], "ET_DYN");

    let interp_bytes = b"/lib64/ld-linux-x86-64.so.2\0";
    let with_interp = build_synthetic_elf64(
        2,
        62,
        &[(1, 0, pie_off), (3, pie_off, interp_bytes.len() as u64)],
        interp_bytes,
    );
    assert!(linux_payload::verify_elf_bytes(&with_interp, "interp").is_err());

    let mut dt_needed = [0u8; 32];
    dt_needed[0..8].copy_from_slice(&1u64.to_le_bytes());
    let with_needed = build_synthetic_elf64(3, 62, &[(1, 0, pie_off), (2, pie_off, 32)], &dt_needed);
    assert!(linux_payload::verify_elf_bytes(&with_needed, "needed").is_err());

    let wrong_arch = build_synthetic_elf64(2, 183, &[(1, 0, 120)], b"arm64");
    assert!(linux_payload::verify_elf_bytes(&wrong_arch, "arm64").is_err());

    let with_gui = build_synthetic_elf64(2, 62, &[(1, 0, 120)], b"linked against libX11.so.6");
    assert!(linux_payload::verify_elf_bytes(&with_gui, "gui-lib").is_err());

    let truncated = build_synthetic_elf64(2, 62, &[(1, 0, 4096)], b"short");
    assert!(linux_payload::verify_elf_bytes(&truncated, "truncated").is_err());
    Ok(())
}

#[test]
fn release_staging_audits_blacklist_extensions_links_and_sums() -> Result<()> {
    let tmp = TempDir::create("staging")?;
    let stage = tmp.0.join("windows");
    fs::create_dir_all(stage.join("resources/web"))?;
    fs::write(stage.join("coop-desktop.exe"), b"MZdesktop")?;
    fs::write(stage.join("coop-server.exe"), b"MZserver")?;
    fs::write(stage.join("resources/web/index.html"), b"<!doctype html>")?;

    let write_opts = release_staging::StagingOptions {
        dir: stage.clone(),
        sums_path: None,
        write_sums: true,
        verify_sums: true,
        json_output: false,
    };
    let report = release_staging::check_staging(&write_opts)?;
    assert_eq!(report["file_count"], 3);
    assert_eq!(report["sums_status"], "written+verified");
    assert!(stage.join("SHA256SUMS.txt").is_file());

    let verify_opts = release_staging::StagingOptions {
        dir: stage.clone(),
        sums_path: None,
        write_sums: false,
        verify_sums: true,
        json_output: false,
    };
    assert_eq!(release_staging::check_staging(&verify_opts)?["sums_status"], "verified");

    // Mutated payload must fail SHA256SUMS verification.
    fs::write(stage.join("coop-server.exe"), b"MZtampered")?;
    assert!(release_staging::check_staging(&verify_opts).is_err());
    fs::write(stage.join("coop-server.exe"), b"MZserver")?;

    // Unlisted extra file must fail SHA256SUMS verification.
    fs::write(stage.join("extra.txt"), b"unlisted")?;
    assert!(release_staging::check_staging(&verify_opts).is_err());
    fs::remove_file(stage.join("extra.txt"))?;

    // Forbidden runtime binaries and debug/dump artifacts must be rejected.
    for bad in ["node.exe", "libcef.dll", "electron.exe", "coop-desktop.pdb", "crash.dmp"] {
        let p = stage.join(bad);
        fs::write(&p, b"bad")?;
        assert!(release_staging::check_staging(&verify_opts).is_err(), "expected reject for {bad}");
        fs::remove_file(&p)?;
    }

    // Forbidden symlink / Windows NTFS junction must be rejected.
    let target_dir = tmp.0.join("outside-target");
    fs::create_dir_all(&target_dir)?;
    let link_path = stage.join("linked-dir");
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link_path)
            .arg(&target_dir)
            .status()?;
        assert!(status.success(), "mklink /J should succeed");
        assert!(release_staging::check_staging(&verify_opts).is_err());
        let _ = fs::remove_dir(&link_path);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target_dir, &link_path)?;
        assert!(release_staging::check_staging(&verify_opts).is_err());
        let _ = fs::remove_file(&link_path);
    }
    assert_eq!(release_staging::check_staging(&verify_opts)?["sums_status"], "verified");
    Ok(())
}
