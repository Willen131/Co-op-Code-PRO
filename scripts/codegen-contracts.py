#!/usr/bin/env python3
"""Thin compatibility forwarder to `cargo xtask contracts generate`."""
import os, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO = os.environ.get("CARGO") or "cargo"
CMD = [CARGO, "run", "--quiet", "--manifest-path", str(ROOT / "Cargo.toml"), "-p", "xtask", "--", "contracts", "generate"]
raise SystemExit(subprocess.run(CMD + sys.argv[1:]).returncode)
