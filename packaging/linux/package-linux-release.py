#!/usr/bin/env python3
"""Thin compatibility forwarder to `cargo xtask release linux`."""
import json, os, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CARGO = os.environ.get("CARGO") or "cargo"
CMD = [CARGO, "run", "--quiet", "--manifest-path", str(ROOT / "Cargo.toml"), "-p", "xtask", "--", "release", "linux"]


def build_linux_tar_zst(binary_path: Path, output_path: Path, service_path: Path | None = None, level: int = 10) -> dict[str, object]:
    args = ["--binary", str(binary_path), "--output", str(output_path), "--level", str(level)]
    if service_path is not None:
        args += ["--service", str(service_path)]
    return json.loads(subprocess.check_output(CMD + args, text=True))


if __name__ == "__main__":
    raise SystemExit(subprocess.run(CMD + sys.argv[1:]).returncode)
