"""Run with python -B -m unittest discover -s scripts/approval-journey."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import psutil

import desktop


@unittest.skipUnless(os.name == "nt", "Win32 image paths")
class DesktopChildren(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="coop-ime-")
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        self.ime = self.base / "SogouInput" / "16.6.0.4952" / "SGTool.exe"
        self.ime.parent.mkdir(parents=True)
        shutil.copyfile(Path(os.environ["SystemRoot"]) / "System32/findstr.exe", self.ime)

    def test_only_exact_registered_image_outside_fixture_roots_is_exempt(self):
        roots = (self.base / "work", self.base / "temp")
        self.assertTrue(desktop.verified_host_ime(self.ime, {self.ime}, roots))
        self.assertFalse(desktop.verified_host_ime(self.ime, set(), roots))
        self.assertFalse(desktop.verified_host_ime(self.ime, {self.ime}, (self.base,)))
        for name in ("coop-desktop.exe", "coop-server.exe", "msedgewebview2.exe",
                     "coop-cef-sidecar.exe", "SGTool.exe"):
            image = self.ime.parent.parent / name
            image.touch()
            with self.subTest(name=name):
                self.assertFalse(desktop.verified_host_ime(image, {self.ime}, roots))
        self.ime.unlink()
        self.assertFalse(desktop.verified_host_ime(self.ime, {self.ime}, roots))

    def test_temp_copy_named_sgtool_counts_as_a_live_business_child(self):
        # This process is real and blocks on our private pipe until cleanup.
        with subprocess.Popen([str(self.ime), "."], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              creationflags=subprocess.CREATE_NO_WINDOW) as child:
            try:
                process = psutil.Process(child.pid)
                diagnostics = []
                tracked, protected = desktop.business_children([process], (self.base,), diagnostics)
                self.assertEqual([process], tracked)
                self.assertFalse(protected)
                # An unregistered external IME candidate still fails the survivor check.
                tracked, protected = desktop.business_children([process], (self.base / "other",), diagnostics)
                self.assertEqual([process], tracked)
                self.assertIn(process, protected)
                self.assertEqual([], diagnostics)
                self.assertIsNone(child.poll())
            finally:
                stdout, _ = child.communicate(input=b"done\r\n", timeout=5)
                self.assertEqual(b"done", stdout.strip())
        self.assertEqual(([], set()), desktop.business_children([process], (self.base,), []))


if __name__ == "__main__":
    unittest.main()
