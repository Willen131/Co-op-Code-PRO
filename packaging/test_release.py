"""Release layout and privacy checks without compiling or executing an installer."""
import argparse
import importlib.util
import json
import os
import runpy
from pathlib import Path
import tempfile
import unittest
from unittest.mock import MagicMock, patch
import zipfile


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/build-release-v0.2.0.py"
spec = importlib.util.spec_from_file_location("release", SCRIPT)
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class ReleaseTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="release test ")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.out = self.root / "out"
        self.cef = self.root / "cef"
        self.cef.mkdir()
        archive = self.cef / release.CEF_ARCHIVE_NAME
        archive.write_bytes(b"test archive")
        (self.cef / "manifest.json.sig").write_bytes(b"fixture")
        (self.cef / "manifest.json").write_text(json.dumps({
            "id": "embedded-browser-cef", "version": "0.2.0", "os": "windows", "arch": "x86_64",
            "archive_size_bytes": archive.stat().st_size, "archive_sha256": release.sha256_file(archive),
        }), encoding="utf-8")

    def test_cef_layout_and_checksums(self):
        (self.cef / "signing.key").write_bytes(b"private")
        assets = release.stage_cef_bundle(self.cef, self.out)
        self.assertEqual({p.name for p in assets}, set(release.CEF_FILES))
        self.assertFalse(list(self.out.rglob("signing.key")))
        for asset in assets:
            nested = self.out / "extensions/embedded-browser-cef" / asset.name
            self.assertEqual(asset.read_bytes(), nested.read_bytes())
        sums = release.write_sha256sums(self.out, assets)
        expected = "".join(f"{release.sha256_file(p)}  {p.name}\n" for p in sorted(assets))
        self.assertEqual(sums.read_bytes(), expected.encode())

    def test_rejects_modified_archive_and_missing_signature(self):
        archive = self.cef / release.CEF_ARCHIVE_NAME
        archive.write_bytes(b"fake archive")
        with self.assertRaisesRegex(ValueError, "manifest"):
            release.stage_cef_bundle(self.cef, self.out)
        (self.cef / "manifest.json.sig").unlink()
        with self.assertRaisesRegex(ValueError, "manifest.json.sig"):
            release.stage_cef_bundle(self.cef, self.out)
        self.assertFalse(self.out.exists())

    def test_rejects_debug_files_and_bundled_runtimes(self):
        for name in ("core.DMP", "crash.mdmp", "symbols.PDB", "app.asar", "libnode.dll"):
            with self.subTest(name=name):
                path = self.root / name
                path.touch()
                with self.assertRaises(ValueError):
                    release.validate_windows_payload(self.root, allow_sourcemaps=True)
                path.unlink()

    def test_output_protection(self):
        with self.assertRaises(ValueError):
            release.safe_reset_dir(self.root, self.root)
        self.out.mkdir()
        os.link(self.cef / "manifest.json", self.out / "manifest.json")
        with self.assertRaisesRegex(ValueError, "Unsafe"):
            release.stage_cef_bundle(self.cef, self.out)

    def test_explicit_tools_and_utf8_linux_metadata(self):
        with patch.object(release.shutil, "which", return_value=str(SCRIPT)):
            with self.assertRaises(FileNotFoundError):
                release.find_makensis(self.root / "missing")
        with patch.dict(os.environ, {}, clear=True):
            with self.assertRaises(FileNotFoundError):
                release.winshell_plugin(self.root / "makensis.exe")
        linux = release.load_linux_packager()
        output = self.root / "发行版.tar.zst"
        result = {"archive": str(output)}
        raw = json.dumps(result, ensure_ascii=False).encode("utf-8")
        with patch.object(linux.subprocess, "check_output", return_value=raw) as run:
            self.assertEqual(linux.build_linux_tar_zst(self.root / "server", output), result)
            self.assertNotIn("text", run.call_args.kwargs)

    def test_sandbox_requires_release_inputs_from_this_run(self):
        old = self.root / release.INSTALLER_NAME
        old.write_bytes(b"unrelated installer")
        scratch = self.root / "scratch"
        scratch.mkdir()
        web = self.root / "web"
        web.mkdir()
        args = argparse.Namespace(assemble=False, rebuild_sandbox_installer=False, desktop_exe=None,
                                  server_exe=None, web_dist=web, include_sourcemaps=False)
        tool = self.root / "makensis.exe"
        with (
            patch.multiple(release, REPO_ROOT=self.root, RELEASE_DIR=self.root, CACHE_STAGE_DIR=self.out),
            patch.object(release, "compile_nsis") as compile_nsis,
        ):
            with self.assertRaises(FileNotFoundError):
                release.sandbox_inputs(args, scratch, tool)
            for name in ("coop-server.exe", "coop-desktop.exe"):
                exe = self.root / "target/release" / name
                exe.parent.mkdir(parents=True, exist_ok=True)
                exe.write_bytes(b"fresh")
            with self.assertRaisesRegex(ValueError, "index.html"):
                release.sandbox_inputs(args, scratch, tool)
            for name in ("LICENSE", "THIRD-PARTY-NOTICES.txt", "third-party-licenses/native.txt"):
                file = self.root / name
                file.parent.mkdir(exist_ok=True)
                file.write_bytes(b"fixture")
            (web / "index.html").write_bytes(b"page")
            (web / "main.js").write_bytes(b"script")
            installer, stage = release.sandbox_inputs(args, scratch, tool)
            compile_nsis.assert_called_once_with(tool, stage, installer, has_linux_payload=True,
                                                sandbox_no_registry=True, allow_sourcemaps=False)
            self.assertEqual(installer, scratch / release.INSTALLER_NAME)
            self.assertEqual((stage / "resources/web/main.js").read_bytes(), b"script")
            self.assertEqual((stage / "coop-server.exe").read_bytes(), b"fresh")
            self.assertEqual(old.read_bytes(), b"unrelated installer")
            args.assemble = True
            self.assertEqual(release.sandbox_inputs(args, scratch, tool), (old, self.out))

    def test_upgrade_registry_cleanup_is_scoped_to_one_run(self):
        registry = MagicMock()
        with patch.dict("sys.modules", winreg=registry):
            harness = runpy.run_path(str(SCRIPT.with_name("test-windows-upgrade.py")))
        root = harness["root"]
        parent = root.rsplit("\\", 1)[0]
        for unsafe in (parent, root + "-other"):
            with self.assertRaises(ValueError):
                harness["remove"](unsafe)
        registry.OpenKey.assert_not_called()
        registry.QueryInfoKey.return_value = (0, 0, 0)
        harness["remove"](root)
        registry.DeleteKey.assert_called_once_with(registry.HKEY_CURRENT_USER, root)
        with self.assertRaisesRegex(RuntimeError, "Expected absent"):
            harness["require_empty_test_registry"]()
        registry.OpenKey.side_effect = FileNotFoundError
        harness["require_empty_test_registry"]()

    def test_assembly_report_and_local_verifier_paths(self):
        tools = self.root / "private tools"
        tools.mkdir()
        for name in ("makensis.exe", "coop-desktop.exe", "coop-server.exe", "coop-server"):
            (tools / name).write_bytes(b"fixture")
        web = self.root / "web"
        web.mkdir()
        (web / "index.html").write_bytes(b"web")
        (web / "client.js.map").write_bytes(b"source")
        args = argparse.Namespace(
            makensis=tools / "makensis.exe", desktop_exe=tools / "coop-desktop.exe",
            server_exe=tools / "coop-server.exe", linux_binary=tools / "coop-server",
            web_dist=web, bundle_linux=True, include_sourcemaps=False, cef_dir=self.cef,
        )

        def stub(path, key="path"):
            path.write_bytes(b"fixture")
            return {key: str(path), "sha256": release.sha256_file(path), "size_bytes": path.stat().st_size}

        for name in ("LICENSE", "THIRD-PARTY-NOTICES.txt", "third-party-licenses/native.txt"):
            dest = self.root / name
            dest.parent.mkdir(exist_ok=True)
            dest.write_bytes(b"fixture")
        with (
            patch.multiple(release, REPO_ROOT=self.root, RELEASE_DIR=self.out,
                           CACHE_STAGE_DIR=self.root / ".tmp/windows"),
            patch.object(release, "compile_nsis", side_effect=lambda *a, **kw: stub(a[2])),
            patch.object(release, "build_compact_portable", side_effect=lambda *a, **kw: stub(a[1])),
            patch.object(release, "load_linux_packager") as linux,
        ):
            linux.return_value.build_linux_tar_zst.side_effect = lambda src, dst: stub(dst, "archive")
            report = release.run_assemble(args)
            args.linux_binary = tools / "missing"
            with self.assertRaises(FileNotFoundError):
                release.run_assemble(args)

        self.assertNotIn(self.root.name, json.dumps(report))
        self.assertNotIn(tools.name, json.dumps(report))
        local = json.loads((self.out / release.MANIFEST_NAME).read_bytes())
        self.assertEqual(local, report)
        self.assertEqual(local["checksums_file"], "SHA256SUMS.txt")
        expected = {
            "windows_nsis_installer": release.INSTALLER_NAME,
            "windows_portable_zip": release.PORTABLE_NAME,
            "windows_portable_tar_xz": release.COMPACT_PORTABLE_NAME,
            "linux_musl_tar_zst": release.LINUX_ARCHIVE_NAME,
            "cef_extension_bundle": "extensions/embedded-browser-cef",
        }
        self.assertEqual(set(local["artifacts"]), set(expected))
        for name, record in local["artifacts"].items():
            key = "archive" if "archive" in record else "path"
            self.assertEqual(record[key], expected[name])
            path = self.out / record[key]
            self.assertTrue(path.resolve().is_relative_to(self.out.resolve()))
            self.assertTrue(path.exists())
        self.assertEqual(len((self.out / "SHA256SUMS.txt").read_bytes().splitlines()), 7)
        with zipfile.ZipFile(self.out / release.PORTABLE_NAME) as archive:
            self.assertIn("resources/payloads/coop-server-linux-x86_64-musl", archive.namelist())
            self.assertNotIn("resources/web/client.js.map", archive.namelist())


if __name__ == "__main__":
    unittest.main()
