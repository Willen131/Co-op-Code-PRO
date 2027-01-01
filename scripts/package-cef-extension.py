#!/usr/bin/env python3
"""Thin compatibility forwarder to `cargo xtask cef package`."""
import os, shutil, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENV = os.environ.copy()
CARGO = ENV.get("CARGO") or shutil.which("cargo") or "cargo"
cpath = Path(CARGO)
if cpath.is_file() and cpath.parent.name == "bin":
    chome = cpath.parent.parent
    ENV.setdefault("CARGO_HOME", str(chome))
    if (chome.parent / ".rustup").is_dir():
        ENV.setdefault("RUSTUP_HOME", str(chome.parent / ".rustup"))
tdir = Path(ENV.get("CARGO_TARGET_DIR") or (ROOT / "target"))
xbin = tdir / "debug" / ("xtask.exe" if os.name == "nt" else "xtask")
CMD = [str(xbin), "cef", "package"] if xbin.is_file() else [
    CARGO, "run", "--quiet", "--manifest-path", str(ROOT / "Cargo.toml"), "-p", "xtask", "--", "cef", "package"
]
raise SystemExit(subprocess.run(CMD + sys.argv[1:], env=ENV).returncode)
