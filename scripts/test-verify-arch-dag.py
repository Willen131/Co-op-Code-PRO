#!/usr/bin/env python3
"""Thin compatibility forwarder to `cargo test -p xtask -- arch_hygiene`."""
import os, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = os.environ.get("CARGO") or "cargo"
CMD = [CARGO, "test", "--quiet", "--manifest-path", str(ROOT / "Cargo.toml"), "-p", "xtask", "--", "arch_hygiene"]
raise SystemExit(subprocess.run(CMD + sys.argv[1:]).returncode)
