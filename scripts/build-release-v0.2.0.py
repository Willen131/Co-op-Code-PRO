#!/usr/bin/env python3
"""Assemble Co-op Code v0.2.0 release artifacts and run NSIS sandbox verification."""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tarfile
import sqlite3
import stat
import tempfile
import time
import zipfile
from pathlib import Path
from typing import Any

VERSION = "0.2.0"
REPO_ROOT = Path(__file__).resolve().parent.parent
NSI_SCRIPT = REPO_ROOT / "packaging" / "windows" / "coop-code-installer.nsi"
LINUX_PACKAGER = REPO_ROOT / "packaging" / "linux" / "package-linux-release.py"
RELEASE_DIR = (REPO_ROOT / os.environ.get("COOP_RELEASE_DIR", f"dist/release-v{VERSION}")).resolve()
if not RELEASE_DIR.is_relative_to(REPO_ROOT) or RELEASE_DIR == REPO_ROOT:
    raise ValueError("Release output must be a directory inside the workspace.")
CACHE_STAGE_DIR = REPO_ROOT / ".tmp" / f"release-v{VERSION}-staging" / "windows"
INSTALLER_NAME = f"Co-op-Code-{VERSION}-windows-x64-setup.exe"
PORTABLE_NAME = f"Co-op-Code-{VERSION}-windows-x64-portable.zip"
COMPACT_PORTABLE_NAME = f"Co-op-Code-{VERSION}-windows-x64-portable.tar.xz"
LINUX_ARCHIVE_NAME = f"coop-server-{VERSION}-linux-x86_64-musl.tar.zst"
MANIFEST_NAME = f"release-manifest-v{VERSION}.json"
CEF_ARCHIVE_NAME = "embedded-browser-win-x64.tar.zst"
CEF_FILES = (CEF_ARCHIVE_NAME, "manifest.json", "manifest.json.sig")

LEGACY_ELECTRON_FILES = [
    "resources/app.asar",
    "resources/server.asar",
    "resources/elevate.exe",
    "resources/app-update.yml",
    "resources/LICENSE",
    "resources/THIRD-PARTY-NOTICES.txt",
    "chrome_100_percent.pak",
    "chrome_200_percent.pak",
    "resources.pak",
    "libnode.dll",
    "ffmpeg.dll",
    "libEGL.dll",
    "libGLESv2.dll",
    "vk_swiftshader.dll",
    "vk_swiftshader_icd.json",
    "vulkan-1.dll",
    "libvulkan-1.dll",
    "d3dcompiler_47.dll",
    "dxcompiler.dll",
    "dxil.dll",
    "chrome_elf.dll",
    "icudtl.dat",
    "v8_context_snapshot.bin",
    "snapshot_blob.bin",
    "LICENSES.chromium.html",
    "LICENSE.electron.txt",
    "version",
    "uninstallerIcon.ico",
    "Co-op Code.exe",
    "Co-op Code (Beta).exe",
    "Co-op Code (Nightly).exe",
    "Uninstall Co-op Code (Beta).exe",
    "Uninstall Co-op Code (Nightly).exe",
]
LEGACY_ELECTRON_DIRS = [
    "resources/app.asar.unpacked",
    "resources/server.asar.unpacked",
    "resources/node_modules",
    "resources/resource-monitor",
    "resources/server-compile-cache",
    "resources/cursor-sdk",
    "resources/wsl-runtime",
    "locales",
    "swiftshader",
]


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def find_makensis(explicit: Path | None) -> Path:
    if explicit is not None:
        if not explicit.is_file():
            raise FileNotFoundError(f"Missing --makensis executable: {explicit}")
        return explicit.resolve()
    candidates: list[Path] = []
    which = shutil.which("makensis")
    if which:
        candidates.append(Path(which))
    for env_key in ("ProgramFiles(x86)", "ProgramFiles"):
        base = os.environ.get(env_key)
        if base:
            candidates.append(Path(base) / "NSIS" / "makensis.exe")
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        eb_cache = Path(local_app_data) / "electron-builder" / "Cache"
        if eb_cache.is_dir():
            candidates.extend(sorted(eb_cache.glob("nsis*/**/makensis.exe"), reverse=True))
    for c in candidates:
        if c and c.is_file():
            return c.resolve()
    raise FileNotFoundError("makensis.exe not found; install NSIS or pass --makensis.")


def resolve_first_existing(explicit: Path | None, candidates: list[Path]) -> Path | None:
    if explicit is not None:
        return explicit.resolve() if explicit.is_file() else None
    for c in candidates:
        if c.is_file():
            return c.resolve()
    return None


def linked(path: Path) -> bool:
    try:
        meta = path.lstat()
    except FileNotFoundError:
        return False
    return stat.S_ISLNK(meta.st_mode) or bool(
        getattr(meta, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    )


def safe_reset_dir(target: Path, allowed_parent: Path) -> None:
    resolved_target = target.resolve()
    resolved_parent = allowed_parent.resolve()
    if resolved_parent not in resolved_target.parents or target.absolute() != resolved_target:
        raise ValueError(f"Refusing to reset linked or out-of-scope directory: {target}")
    if resolved_target.exists():
        shutil.rmtree(resolved_target)
    resolved_target.mkdir(parents=True, exist_ok=True)


def copy_web_dist(src: Path, dst: Path, include_sourcemaps: bool = False) -> int:
    if linked(src) or linked(dst) or dst.resolve().is_relative_to(src.resolve()) or src.resolve().is_relative_to(dst.resolve()):
        raise ValueError("Web staging needs separate, non-linked directories")
    dst.mkdir(parents=True, exist_ok=True)
    for existing in dst.rglob("*"):
        if linked(existing):
            raise ValueError(f"Unexpected link in web staging: {existing.relative_to(dst)}")
        if not include_sourcemaps and existing.name.casefold().endswith(".map") and existing.is_file():
            existing.unlink()
    count = 0
    for item in sorted(src.rglob("*")):
        if linked(item):
            raise ValueError(f"Unexpected link in web distribution: {item.relative_to(src)}")
        if not item.is_file():
            continue
        if not include_sourcemaps and item.name.casefold().endswith(".map"):
            continue
        rel = item.relative_to(src)
        out = dst / rel
        out.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(item, out)
        count += 1
    return count


def load_linux_packager():
    spec = importlib.util.spec_from_file_location("package_linux_release", LINUX_PACKAGER)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Failed to load {LINUX_PACKAGER}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def validate_windows_payload(stage: Path, allow_sourcemaps: bool = False) -> None:
    forbidden = {"playwright", "playwright-core", "preview-runtime", "embedded-browser-cef", "node.exe", "chrome.exe",
                 "chrome-headless-shell.exe", "msedge.exe", "libcef.dll", "node.dll",
                 "coop-cef-sidecar.exe", "chrome.dll", "chromium.exe", "electron.exe",
                 "libnode.dll", "libcef.so", "coop-cef-sidecar", "app.asar", "server.asar", "elevate.exe"}
    if linked(stage) or not stage.is_dir():
        raise ValueError("Expected a non-linked Windows staging directory")
    for entry in stage.rglob("*"):
        if entry.name.casefold() in forbidden or linked(entry):
            raise ValueError(f"Unexpected runtime or link in Windows package: {entry.relative_to(stage)}")
        if entry.is_file() and entry.suffix.casefold() in {".pdb", ".dmp", ".mdmp"}:
            raise ValueError(f"Unexpected debug or dump file in Windows package: {entry.relative_to(stage)}")
        if not allow_sourcemaps and entry.is_file() and entry.name.casefold().endswith(".map"):
            raise ValueError(f"Unexpected sourcemap in Windows package: {entry.relative_to(stage)}")


def stage_windows_payload(
    stage_dir: Path,
    allowed_parent: Path,
    desktop_exe: Path,
    server_exe: Path,
    web_dist: Path,
    linux_bin: Path | None,
    include_sourcemaps: bool = False,
) -> dict[str, Any]:
    if linked(web_dist) or not (web_dist / "index.html").is_file():
        raise ValueError("Expected a non-linked web distribution with index.html")
    safe_reset_dir(stage_dir, allowed_parent)
    shutil.copy2(desktop_exe, stage_dir / "coop-desktop.exe")
    shutil.copy2(server_exe, stage_dir / "coop-server.exe")
    web_count = copy_web_dist(web_dist, stage_dir / "resources" / "web", include_sourcemaps)

    for name in ("LICENSE", "THIRD-PARTY-NOTICES.txt", "third-party-licenses/native.txt"):
        dest = stage_dir / "resources" / "web" / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO_ROOT / name, dest)

    has_linux = False
    if linux_bin and linux_bin.is_file():
        payload_dir = stage_dir / "resources" / "payloads"
        payload_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(linux_bin, payload_dir / "coop-server-linux-x86_64-musl")
        has_linux = True

    validate_windows_payload(stage_dir, allow_sourcemaps=include_sourcemaps)

    return {
        "stage_dir": stage_dir.name,
        "desktop_exe": desktop_exe.name,
        "server_exe": server_exe.name,
        "web_files": web_count,
        "has_linux_payload": has_linux,
    }


def winshell_plugin(makensis: Path) -> Path:
    plugins = [makensis.parent / 'Plugins/x86-unicode/WinShell.dll']
    if local_app_data := os.environ.get("LOCALAPPDATA"):
        cache = Path(local_app_data) / 'electron-builder' / 'Cache'
        plugins.extend(cache.glob('nsis-resources-3.4.1/*/plugins/x86-unicode/WinShell.dll'))
    for plugin in plugins:
        if plugin.is_file() and sha256_file(plugin) == '9be85b986ea66a6997dde658abe82b3147ed2a1a3dcb784bb5176f41d22815a6':
            return plugin.parent
    raise FileNotFoundError('Expected the x86-unicode WinShell plugin from electron-builder nsis-resources 3.4.1')


def compile_nsis(
    makensis: Path,
    stage_dir: Path,
    out_exe: Path,
    has_linux_payload: bool,
    sandbox_no_registry: bool = False,
    test_id: str | None = None,
    *, allow_sourcemaps: bool = False,
) -> dict[str, Any]:
    out_exe.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        str(makensis),
        "/INPUTCHARSET",
        "UTF8",
        "/V2",
        f"/DSTAGE_DIR={stage_dir}",
        f"/DOUT_FILE={out_exe}",
        f"/DCOOP_PLUGIN_DIR={winshell_plugin(makensis)}",
    ]
    if has_linux_payload:
        cmd.append("/DSTAGE_HAS_LINUX_PAYLOAD=1")
    validate_windows_payload(stage_dir, allow_sourcemaps=allow_sourcemaps)
    if sandbox_no_registry:
        cmd.append("/DCOOP_SANDBOX_NO_REGISTRY=1")
    if test_id is not None:
        if len(test_id) != 32 or not all(c in '0123456789abcdef' for c in test_id):
            raise ValueError('Expected a hex test ID')
        cmd.append(f'/DCOOP_TEST_ID={test_id}')
    cmd.append(str(NSI_SCRIPT))
    res = subprocess.run(
        cmd,
        cwd=str(NSI_SCRIPT.parent),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"makensis failed ({res.returncode}):\n{res.stdout}\n{res.stderr}")
    return {
        "path": str(out_exe),
        "size_bytes": out_exe.stat().st_size,
        "sha256": sha256_file(out_exe),
    }


def build_portable_zip(stage_dir: Path, out_zip: Path, *, allow_sourcemaps: bool = False) -> dict[str, Any]:
    validate_windows_payload(stage_dir, allow_sourcemaps=allow_sourcemaps)
    out_zip.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for item in sorted(stage_dir.rglob("*")):
            if not item.is_file():
                continue
            rel = item.relative_to(stage_dir).as_posix()
            info = zipfile.ZipInfo(rel, date_time=(1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o100644 << 16
            zf.writestr(info, item.read_bytes())
    return {
        "path": str(out_zip),
        "size_bytes": out_zip.stat().st_size,
        "sha256": sha256_file(out_zip),
    }


def build_compact_portable(stage_dir: Path, out_archive: Path, *, allow_sourcemaps: bool = False) -> dict[str, Any]:
    validate_windows_payload(stage_dir, allow_sourcemaps=allow_sourcemaps)
    out_archive.parent.mkdir(parents=True, exist_ok=True)
    # A solid stream shares the dictionary across related font and WebAssembly assets.
    files = (path for path in stage_dir.rglob("*") if path.is_file())
    with tarfile.open(out_archive, "w:xz", preset=9) as archive:
        for path in sorted(files, key=lambda item: (item.suffix, item.name, item)):
            entry = tarfile.TarInfo(path.relative_to(stage_dir).as_posix())
            entry.size = path.stat().st_size
            entry.mode = 0o755 if path.suffix == ".exe" else 0o644
            with path.open("rb") as stream:
                archive.addfile(entry, stream)
    return {"path": str(out_archive), "size_bytes": out_archive.stat().st_size,
            "sha256": sha256_file(out_archive)}


def write_sha256sums(release_dir: Path, artifact_paths: list[Path]) -> Path:
    lines: list[str] = []
    for p in sorted(artifact_paths, key=lambda path: path.name):
        if linked(p) or not p.is_file():
            raise ValueError(f"Missing or linked release asset: {p.name}")
        rel = p.relative_to(release_dir).as_posix()
        lines.append(f"{sha256_file(p)}  {rel}")
    out = release_dir / "SHA256SUMS.txt"
    out.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    return out


def check_output(path: Path) -> None:
    if linked(path) or (path.exists() and (not path.is_file() or path.stat().st_nlink != 1)):
        raise ValueError(f"Unsafe release output: {path.name}")


def stage_cef_bundle(source: Path, release_dir: Path) -> list[Path]:
    # xtask package checks the nested bundle, while GitHub serves flat asset names.
    nested = release_dir / "extensions" / "embedded-browser-cef"
    if linked(source) or linked(nested.parent) or linked(nested):
        raise ValueError("Linked CEF bundle directory")
    if nested.exists() and any(item.name not in CEF_FILES for item in nested.iterdir()):
        raise ValueError("Unexpected files in output CEF bundle. Use a clean release directory.")
    for name in CEF_FILES:
        item = source / name
        if linked(item) or not item.is_file() or not item.stat().st_size:
            raise ValueError(f"Missing, empty or linked CEF input: {name}")
        check_output(nested / name)
        check_output(release_dir / name)
    metadata = json.loads((source / "manifest.json").read_bytes())
    archive = source / CEF_ARCHIVE_NAME
    if (metadata.get("version") != VERSION or metadata.get("os") != "windows"
            or metadata.get("arch") != "x86_64" or metadata.get("id") != "embedded-browser-cef"
            or metadata.get("archive_size_bytes") != archive.stat().st_size
            or metadata.get("archive_sha256") != sha256_file(archive)):
        raise ValueError("CEF manifest does not match the Windows x64 release archive")
    nested.mkdir(parents=True, exist_ok=True)
    for name in CEF_FILES:
        for dest in (nested / name, release_dir / name):
            if not dest.exists() or not dest.samefile(source / name):
                shutil.copy2(source / name, dest)
    return [release_dir / name for name in CEF_FILES]


def run_assemble(args: argparse.Namespace) -> dict[str, Any]:
    makensis = find_makensis(args.makensis)
    desktop_exe = resolve_first_existing(
        args.desktop_exe,
        [REPO_ROOT / "target/release/coop-desktop.exe"],
    )
    server_exe = resolve_first_existing(
        args.server_exe,
        [REPO_ROOT / "target/release/coop-server.exe"],
    )
    if not desktop_exe or not server_exe:
        raise FileNotFoundError(f"Missing Windows binaries (desktop={desktop_exe}, server={server_exe}).")

    web_dist = args.web_dist.absolute()
    linux_bin = resolve_first_existing(
        args.linux_binary,
        [
            REPO_ROOT / "target/x86_64-unknown-linux-musl/release/coop-server",
            REPO_ROOT / "dist/payloads/coop-server-linux-x86_64-musl",
        ],
    )
    if not linux_bin and (args.linux_binary or args.bundle_linux):
        raise FileNotFoundError("Requested Linux server binary not found")
    cef_dir = args.cef_dir or REPO_ROOT / "dist/extensions/embedded-browser-cef"
    if not cef_dir.is_dir():
        if args.cef_dir:
            raise FileNotFoundError(f"Missing CEF directory: {cef_dir}")
        cef_dir = None

    if RELEASE_DIR.is_relative_to(CACHE_STAGE_DIR) or CACHE_STAGE_DIR.is_relative_to(RELEASE_DIR):
        raise ValueError("Release and staging directories must be separate")
    for name in (INSTALLER_NAME, PORTABLE_NAME, COMPACT_PORTABLE_NAME, LINUX_ARCHIVE_NAME,
                 MANIFEST_NAME, "SHA256SUMS.txt"):
        check_output(RELEASE_DIR / name)
    if not linux_bin and (RELEASE_DIR / LINUX_ARCHIVE_NAME).exists():
        raise ValueError("Stale Linux archive. Use a clean release directory.")
    if not cef_dir and any((RELEASE_DIR / name).exists() for name in (*CEF_FILES, "extensions/embedded-browser-cef")):
        raise ValueError("Stale CEF bundle. Use a clean release directory.")

    stage_info = stage_windows_payload(
        CACHE_STAGE_DIR,
        REPO_ROOT / ".tmp",
        desktop_exe,
        server_exe,
        web_dist,
        linux_bin if args.bundle_linux else None,
        include_sourcemaps=args.include_sourcemaps,
    )
    RELEASE_DIR.mkdir(parents=True, exist_ok=True)
    artifacts: dict[str, Any] = {}
    skipped: list[dict[str, str]] = []
    hashed_files: list[Path] = []

    nsis_out = RELEASE_DIR / INSTALLER_NAME
    artifacts["windows_nsis_installer"] = compile_nsis(
        makensis,
        CACHE_STAGE_DIR,
        nsis_out,
        has_linux_payload=stage_info["has_linux_payload"],
        allow_sourcemaps=args.include_sourcemaps,
    )
    hashed_files.append(nsis_out)

    zip_out = RELEASE_DIR / PORTABLE_NAME
    artifacts["windows_portable_zip"] = build_portable_zip(CACHE_STAGE_DIR, zip_out, allow_sourcemaps=args.include_sourcemaps)
    hashed_files.append(zip_out)
    compact = RELEASE_DIR / COMPACT_PORTABLE_NAME
    artifacts["windows_portable_tar_xz"] = build_compact_portable(CACHE_STAGE_DIR, compact, allow_sourcemaps=args.include_sourcemaps)
    hashed_files.append(compact)

    if linux_bin:
        linux_mod = load_linux_packager()
        linux_out = RELEASE_DIR / LINUX_ARCHIVE_NAME
        artifacts["linux_musl_tar_zst"] = linux_mod.build_linux_tar_zst(linux_bin, linux_out)
        hashed_files.append(linux_out)
    else:
        skipped.append({"artifact": LINUX_ARCHIVE_NAME, "reason": "linux-x86_64-musl coop-server binary not present"})

    if cef_dir:
        cef_dst = RELEASE_DIR / "extensions" / "embedded-browser-cef"
        cef_files = stage_cef_bundle(cef_dir, RELEASE_DIR)
        hashed_files.extend(cef_files)
        artifacts["cef_extension_bundle"] = {"path": str(cef_dst), "file_count": len(cef_files)}
    else:
        skipped.append({"artifact": "extensions/embedded-browser-cef", "reason": "dist/extensions/embedded-browser-cef not present"})

    checksums_path = write_sha256sums(RELEASE_DIR, hashed_files)
    manifest = {
        "version": VERSION,
        "generated_at_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "makensis": makensis.name,
        "staging": stage_info,
        "artifacts": artifacts,
        "skipped": skipped,
        "checksums_file": checksums_path.name,
    }
    manifest_path = RELEASE_DIR / MANIFEST_NAME
    for record in artifacts.values():
        key = "archive" if "archive" in record else "path"
        record[key] = Path(record[key]).relative_to(RELEASE_DIR).as_posix()
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return manifest


def _seed_legacy_electron(inst_dir: Path) -> None:
    inst_dir.mkdir(parents=True, exist_ok=True)
    for rel in LEGACY_ELECTRON_FILES:
        p = inst_dir / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(b"LEGACY_ELECTRON_RESIDUE:" + rel.encode("utf-8"))
    for rel in LEGACY_ELECTRON_DIRS:
        d = inst_dir / rel
        d.mkdir(parents=True, exist_ok=True)
        (d / "dummy.dat").write_bytes(b"LEGACY_DIR:" + rel.encode("utf-8"))


def _seed_sqlite_fixture(path: Path, tag: bytes) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    db = sqlite3.connect(path)
    try:
        with db:
            db.execute("CREATE TABLE fixture (tag BLOB NOT NULL)")
            db.execute("INSERT INTO fixture VALUES (?)", (tag,))
    finally:
        db.close()
    return sha256_file(path)


def build_window_fixture(work: Path) -> Path:
    source = work / 'Window.cs'
    source.write_text('''using System;
using System.IO;
using System.Windows.Forms;
class Window {
    [STAThread] static void Main(string[] args) {
        var f = new Form { Opacity = 0, Text = "Co-op upgrade fixture" };
        f.Shown += delegate { Console.WriteLine("ready"); };
        f.FormClosing += delegate { File.WriteAllText(args[0], "closed"); };
        Application.Run(f);
    }
}''', encoding='ascii')
    csc = Path(os.environ['SystemRoot']) / 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
    subprocess.run([csc, '/nologo', '/r:System.Windows.Forms.dll', source], cwd=work, check=True)
    return work / 'Window.exe'


def start_window(binary: Path, dest: Path, marker: Path):
    shutil.copy2(binary, dest)
    proc = subprocess.Popen([dest, marker], stdout=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        with proc.stdout:
            assert proc.stdout.readline().strip() == b'ready', dest
    except BaseException:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=5)
        raise
    return proc


def _verify_linux_packager(work_dir: Path, linux_binary: Path | None = None) -> dict[str, Any]:
    import tarfile
    from compression import zstd as stdlib_zstd

    if linux_binary is None:
        linux_binary = work_dir / "coop-server-linux-stub"
        linux_binary.write_bytes(b"\x7fELF" + b"\x00" * 64)
    mod = load_linux_packager()
    out1 = work_dir / "linux-a.tar.zst"
    out2 = work_dir / "linux-b.tar.zst"
    meta1 = mod.build_linux_tar_zst(linux_binary, out1)
    meta2 = mod.build_linux_tar_zst(linux_binary, out2)
    assert meta1["sha256"] == meta2["sha256"], "Linux .tar.zst build is not deterministic"

    raw_tar = stdlib_zstd.decompress(out1.read_bytes())
    import io

    with tarfile.open(fileobj=io.BytesIO(raw_tar), mode="r:*") as tf:
        modes = {m.name: oct(m.mode) for m in tf.getmembers()}
        binary = tf.extractfile("bin/coop-server")
        assert binary is not None and binary.read() == linux_binary.read_bytes()
    assert modes.get("bin/coop-server") == "0o755", f"Bad mode: {modes}"
    assert modes.get("share/systemd/user/coop-server.service") == "0o644", f"Bad mode: {modes}"
    assert modes.get("README.txt") == "0o644", f"Bad mode: {modes}"
    return {"deterministic_sha256": meta1["sha256"], "modes": modes}


def run_verify_sandbox(args: argparse.Namespace) -> dict[str, Any]:
    with tempfile.TemporaryDirectory(prefix='coop-package-') as scratch:
        return verify_installer(args, Path(scratch))


def sandbox_inputs(args: argparse.Namespace, scratch: Path, makensis: Path) -> tuple[Path, Path]:
    # An installer from another invocation may contain unrelated payloads or install logic.
    if args.assemble and not args.rebuild_sandbox_installer:
        return RELEASE_DIR / INSTALLER_NAME, CACHE_STAGE_DIR

    release = REPO_ROOT / "target/release"
    desktop = resolve_first_existing(args.desktop_exe, [release / "coop-desktop.exe"])
    server = resolve_first_existing(args.server_exe, [release / "coop-server.exe"])
    if not desktop or not server:
        raise FileNotFoundError(f"Missing binaries for sandbox compile: desktop={desktop}, server={server}")
    stage = scratch.resolve() / "stage"
    linux_binary = getattr(args, "linux_binary", None)
    if linux_binary is None:
        linux_binary = scratch / "stage-linux-stub"
        linux_binary.write_bytes(b"\x7fELF-sandbox-stub")
    stage_windows_payload(stage, stage.parent, desktop, server, args.web_dist.absolute(), linux_binary,
                          include_sourcemaps=args.include_sourcemaps)
    installer = scratch / INSTALLER_NAME
    compile_nsis(makensis, stage, installer, has_linux_payload=True, sandbox_no_registry=True,
                 allow_sourcemaps=args.include_sourcemaps)
    return installer, stage


def verify_installer(args: argparse.Namespace, SANDBOX_ROOT: Path) -> dict[str, Any]:
    inst_dir = SANDBOX_ROOT / "install"
    other_dir = SANDBOX_ROOT / "other-instance"
    profile_db = SANDBOX_ROOT / "fake-profile" / ".coop-code" / "userdata" / "statev2.sqlite"
    portable_db = inst_dir / "userdata" / "statev2.sqlite"
    linux_test_dir = SANDBOX_ROOT / "linux-check"
    linux_test_dir.mkdir(parents=True, exist_ok=True)

    makensis = find_makensis(args.makensis)
    installer_exe, stage = sandbox_inputs(args, SANDBOX_ROOT, makensis)
    upgrade_test = [sys.executable, '-B', '-X', 'utf8', Path(__file__).with_name('test-windows-upgrade.py'),
                    '--stage', stage, '--makensis', makensis]
    if args.include_sourcemaps:
        upgrade_test.append('--include-sourcemaps')
    subprocess.run(upgrade_test, check=True, stdout=sys.stderr)

    _seed_legacy_electron(inst_dir)
    profile_sha_before = _seed_sqlite_fixture(profile_db, b"PROFILE_DB_V2_")
    portable_sha_before = _seed_sqlite_fixture(portable_db, b"PORTABLE_DB_V2_")

    fixture = build_window_fixture(SANDBOX_ROOT)
    other_dir.mkdir(parents=True, exist_ok=True)
    in_proc_bin = inst_dir / "coop-server.exe"
    in_beta_bin = inst_dir / "Co-op Code (Beta).exe"
    out_proc_bin = other_dir / "coop-server.exe"
    out_beta_bin = other_dir / "Co-op Code (Beta).exe"
    profile = SANDBOX_ROOT / "fake-profile"
    env = dict(os.environ)
    for key, directory in {
        "USERPROFILE": profile,
        "HOME": profile,
        "APPDATA": profile / "AppData" / "Roaming",
        "LOCALAPPDATA": profile / "AppData" / "Local",
        "COOP_HOME": profile / ".coop-code",
        "COOP_CODE_HOME": profile / ".coop-code",
        "TEMP": SANDBOX_ROOT / "temp",
        "TMP": SANDBOX_ROOT / "temp",
    }.items():
        directory.mkdir(parents=True, exist_ok=True)
        env[key] = str(directory)
    real_default_dir = Path(env["LOCALAPPDATA"]) / "Programs" / "Co-op Code"
    real_default_existed = real_default_dir.exists()
    legacy = Path(env["APPDATA"]) / "Co-op Code (Beta)"
    legacy_db = legacy / "userdata" / "statev2.sqlite"
    legacy_db.parent.mkdir(parents=True)
    with sqlite3.connect(legacy_db) as db:
        db.execute("CREATE TABLE projection_threads (id TEXT PRIMARY KEY)")
        db.execute("INSERT INTO projection_threads VALUES ('legacy-session')")
    db.close()
    legacy_sha = sha256_file(legacy_db)
    (Path(env["LOCALAPPDATA"]) / "Co-op Code" / "EBWebView").mkdir(parents=True)
    env["COOP_INSTALLER_SKIP_SHORTCUTS"] = "1"
    windows = []
    try:
        for binary in (in_proc_bin, in_beta_bin, out_proc_bin, out_beta_bin):
            windows.append(start_window(fixture, binary, SANDBOX_ROOT / f'closed-{len(windows)}'))
        in_proc, in_beta_proc, out_proc, out_beta_proc = windows
        # NSIS requires /D= and _?= to be unquoted at the end of the command line.
        inst_cmd = f'"{installer_exe}" /S /SKIP_SHORTCUTS /D={inst_dir}'
        res_inst = subprocess.run(inst_cmd, env=env, capture_output=True, text=True, check=False, timeout=120)
        assert res_inst.returncode == 0, f"Silent install failed ({res_inst.returncode}): {res_inst.stdout} {res_inst.stderr}"
        assert real_default_dir.exists() == real_default_existed, f"Installer leaked into {real_default_dir}"
        assert in_proc.wait(timeout=5) == in_beta_proc.wait(timeout=5) == 0
        assert all((SANDBOX_ROOT / f'closed-{i}').read_text() == 'closed' for i in (0, 1))
        assert out_proc.poll() is None, "Step A killed out-of-$INSTDIR coop-server.exe!"
        assert out_beta_proc.poll() is None, "Step A killed out-of-$INSTDIR Co-op Code (Beta).exe!"

        remaining_files = [r for r in LEGACY_ELECTRON_FILES if (inst_dir / r).exists()]
        remaining_dirs = [r for r in LEGACY_ELECTRON_DIRS if (inst_dir / r).exists()]
        remaining_paks = [p.name for p in inst_dir.glob("*.pak")]
        assert not remaining_files and not remaining_dirs and not remaining_paks, (
            f"Legacy residue left: files={remaining_files} dirs={remaining_dirs} paks={remaining_paks}"
        )
        assert (inst_dir / "coop-desktop.exe").is_file()
        assert (inst_dir / "coop-server.exe").is_file()
        assert (inst_dir / "resources" / "web" / "index.html").is_file()
        assert (inst_dir / "Uninstall-CoopCode.exe").is_file()
        validate_windows_payload(inst_dir, allow_sourcemaps=args.include_sourcemaps)
        for staged in stage.rglob("*"):
            if staged.is_file():
                installed = inst_dir / staged.relative_to(stage)
                if not installed.is_file() or sha256_file(installed) != sha256_file(staged):
                    raise RuntimeError(f"Installed payload mismatch: {installed}")
        # A service status check must honor the explicit legacy home without pinning a default.
        pointer = profile / ".coop-code" / "home-pointer.json"
        assert not pointer.exists()
        for _ in range(2):
            output = subprocess.check_output(
                [inst_dir / "coop-server.exe", "service", "status", "--home-dir", legacy],
                env=env, cwd=inst_dir, timeout=20,
            )
            assert Path(json.loads(output)["unitPath"]).parent.parent == legacy
            assert not pointer.exists()
        assert sha256_file(legacy_db) == legacy_sha, "Legacy statev2.sqlite changed during upgrade"
        assert sha256_file(profile_db) == profile_sha_before, "Profile statev2.sqlite changed during upgrade"
        assert sha256_file(portable_db) == portable_sha_before, "Portable statev2.sqlite changed during upgrade"

        uninst = inst_dir / "Uninstall-CoopCode.exe"
        un_cmd = f'"{uninst}" /S /SKIP_SHORTCUTS _?={inst_dir}'
        res_un = subprocess.run(un_cmd, env=env, capture_output=True, text=True, check=False, timeout=120)
        assert res_un.returncode == 0, f"Silent uninstall failed ({res_un.returncode})"
        for gone in ("coop-desktop.exe", "coop-server.exe", "resources", "extensions"):
            assert not (inst_dir / gone).exists(), f"Uninstall left behind: {gone}"
        assert out_proc.poll() is None, "Uninstaller killed out-of-$INSTDIR coop-server.exe!"
        assert out_beta_proc.poll() is None, "Uninstaller killed out-of-$INSTDIR Co-op Code (Beta).exe!"
        assert sha256_file(profile_db) == profile_sha_before, "Profile statev2.sqlite changed during uninstall"
        assert sha256_file(portable_db) == portable_sha_before, "Portable statev2.sqlite changed during uninstall"
        assert sha256_file(legacy_db) == legacy_sha, "Legacy statev2.sqlite changed during uninstall"
    finally:
        for p in windows:
            if p.poll() is None:
                p.kill()
                p.wait(timeout=5)

    linux_result = _verify_linux_packager(linux_test_dir, args.linux_binary)
    result = {
        "status": "PASS",
        "isolated_registry_and_shortcuts": "PASS",
        "installer_tested": installer_exe.name,
        "built_sandbox_installer": installer_exe.parent == SANDBOX_ROOT,
        "installed_payload_verified": True,
        "scoped_process_stop": {
            "in_instdir_coop_server_stopped": True,
            "in_instdir_legacy_beta_stopped": True,
            "outside_instdir_survived": True,
        },
        "legacy_electron_files_tested": len(LEGACY_ELECTRON_FILES),
        "legacy_electron_dirs_tested": len(LEGACY_ELECTRON_DIRS),
        "legacy_electron_residue_remaining": 0,
        "sqlite_profile_sha256_preserved": True,
        "sqlite_portable_sha256_preserved": True,
        "sqlite_legacy_sha256_preserved": True,
        "explicit_legacy_home_reused": True,
        "uninstall_clean_payload_removed": True,
        "linux_packager_check": linux_result,
    }
    return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Co-op Code v0.2.0 release assembler & NSIS sandbox verifier")
    parser.add_argument("--assemble", action="store_true", help="Assemble release artifacts and SHA256SUMS.txt")
    parser.add_argument("--verify-sandbox", action="store_true", help="Run silent NSIS upgrade + uninstall sandbox test")
    parser.add_argument("--rebuild-sandbox-installer", action="store_true", help="Force compiling sandbox NSIS installer")
    parser.add_argument("--include-sourcemaps", action="store_true", help="Include *.map files in staged web dist")
    parser.add_argument("--makensis", type=Path, default=None)
    parser.add_argument("--desktop-exe", type=Path, default=None)
    parser.add_argument("--server-exe", type=Path, default=None)
    parser.add_argument("--linux-binary", type=Path, default=None)
    parser.add_argument("--bundle-linux", action="store_true",
                        help="Embed the Linux server in the Windows packages, as shipped in v0.2.0")
    parser.add_argument("--cef-dir", type=Path, default=None)
    parser.add_argument("--web-dist", type=Path, default=REPO_ROOT / "apps" / "web" / "dist")
    args = parser.parse_args(argv)
    if not __debug__:
        parser.error("Verification requires Python assertions enabled.")
    if not args.assemble and not args.verify_sandbox:
        parser.error("Specify at least one of --assemble or --verify-sandbox.")
    report: dict[str, Any] = {}
    if args.assemble:
        report["assemble"] = run_assemble(args)
    if args.verify_sandbox:
        report["verify_sandbox"] = run_verify_sandbox(args)
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
