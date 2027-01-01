#!/usr/bin/env python3
"""Build, audit, and live-verify stripped static x86_64-unknown-linux-musl coop-server ELF via WSL2."""

from __future__ import annotations

import argparse
import hashlib
import hmac
import json
import os
import secrets
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent


def _wsl_repo_root() -> str:
    resolved = REPO_ROOT.resolve()
    drive = resolved.drive.rstrip(":")
    if len(drive) == 1 and drive.isalpha():
        parts = resolved.parts[1:]
        return "/mnt/" + drive.lower() + "".join("/" + part for part in parts)
    return str(resolved).replace("\\", "/")


WSL_REPO = _wsl_repo_root()
WSL_RUST_ROOT = f"{WSL_REPO}/.cache/wsl-rust"
WSL_RUSTUP_HOME = f"{WSL_RUST_ROOT}/rustup"
WSL_CARGO_HOME = f"{WSL_RUST_ROOT}/cargo"
WSL_TARGET_DIR = f"{WSL_REPO}/.tmp/wsl-target"
WSL_DISTRO = os.environ.get("COOP_WSL_DISTRO") or "Ubuntu-22.04"
TARGET = "x86_64-unknown-linux-musl"
OUT_DIR = REPO_ROOT / "dist" / "payloads"
OUT_ELF = OUT_DIR / "coop-server-linux-x86_64-musl"
OUT_SHA = OUT_DIR / "coop-server-linux-x86_64-musl.sha256"
WSL_OUT_ELF = f"{WSL_REPO}/dist/payloads/coop-server-linux-x86_64-musl"
VERIFY_ROOT = f"{WSL_REPO}/.tmp/coop-v020-wsl-verify-{secrets.token_hex(12)}"


def run_wsl(script: str, *, user: str = "root", input_bytes: bytes | None = None,
            check: bool = True, capture: bool = True) -> subprocess.CompletedProcess[bytes]:
    cmd = ["wsl.exe", "-d", WSL_DISTRO, "-u", user, "--exec", "bash", "-c", script]
    proc = subprocess.run(cmd, input=input_bytes, capture_output=capture, check=False)
    if check and proc.returncode != 0:
        out = (proc.stdout or b"").decode("utf-8", errors="replace")
        err = (proc.stderr or b"").decode("utf-8", errors="replace")
        raise RuntimeError(f"WSL command failed (exit {proc.returncode}):\nSTDOUT:\n{out}\nSTDERR:\n{err}")
    return proc


def build_elf() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    cache_script = (
        f"set -euo pipefail\n"
        f"mkdir -p '{WSL_TARGET_DIR}/tmp'\n"
        f"export TMPDIR='{WSL_TARGET_DIR}/tmp'\n"
        f"export DEBIAN_FRONTEND=noninteractive\n"
        f"if ! command -v musl-gcc >/dev/null 2>&1 || ! command -v cmake >/dev/null 2>&1 "
        f"|| ! command -v pkg-config >/dev/null 2>&1 || ! command -v g++ >/dev/null 2>&1; then\n"
        f"  apt-get update\n"
        f"  apt-get install -y --no-install-recommends musl-tools pkg-config cmake g++ ca-certificates curl binutils file\n"
        f"fi\n"
        f"mkdir -p '{WSL_RUSTUP_HOME}' '{WSL_CARGO_HOME}' '{WSL_TARGET_DIR}'\n"
        f"export RUSTUP_HOME='{WSL_RUSTUP_HOME}'\n"
        f"export CARGO_HOME='{WSL_CARGO_HOME}'\n"
        f"export CARGO_TARGET_DIR='{WSL_TARGET_DIR}'\n"
        f"export PATH=\"$CARGO_HOME/bin:$PATH\"\n"
        f"CMAKE_DIR='{WSL_RUST_ROOT}/cmake'\n"
        f"if [ ! -x \"$CMAKE_DIR/bin/cmake\" ]; then\n"
        f"  mkdir -p \"$CMAKE_DIR\"\n"
        f"  curl -fsSL https://github.com/Kitware/CMake/releases/download/v3.31.6/cmake-3.31.6-linux-x86_64.tar.gz "
        f"| tar -xz -C \"$CMAKE_DIR\" --strip-components=1\n"
        f"fi\n"
        f"MUSL_CROSS='{WSL_RUST_ROOT}/musl-cross'\n"
        f"if [ ! -x \"$MUSL_CROSS/bin/x86_64-linux-musl-g++\" ]; then\n"
        f"  mkdir -p \"$MUSL_CROSS\"\n"
        f"  curl -fsSL https://musl.cc/x86_64-linux-musl-cross.tgz "
        f"| tar -xz -C \"$MUSL_CROSS\" --strip-components=1\n"
        f"fi\n"
        f"export PATH=\"$CMAKE_DIR/bin:$MUSL_CROSS/bin:$PATH\"\n"
        f"cmake --version | head -n 1 && x86_64-linux-musl-g++ --version | head -n 1\n"
        f"if [ ! -x \"$CARGO_HOME/bin/cargo\" ]; then\n"
        f"  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | "
        f"sh -s -- -y --no-modify-path --default-toolchain stable --target {TARGET}\n"
        f"else\n"
        f"  rustup target add {TARGET}\n"
        f"fi\n"
        f"rustc --version && cargo --version\n"
        f"export CC_x86_64_unknown_linux_gnu=gcc\n"
        f"export CXX_x86_64_unknown_linux_gnu=g++\n"
        f"export CC_x86_64_unknown_linux_musl=\"$MUSL_CROSS/bin/x86_64-linux-musl-gcc\"\n"
        f"export CXX_x86_64_unknown_linux_musl=\"$MUSL_CROSS/bin/x86_64-linux-musl-g++\"\n"
        f"export AR_x86_64_unknown_linux_musl=\"$MUSL_CROSS/bin/x86_64-linux-musl-ar\"\n"
        f"export CC=\"$MUSL_CROSS/bin/x86_64-linux-musl-gcc\"\n"
        f"export CXX=\"$MUSL_CROSS/bin/x86_64-linux-musl-g++\"\n"
        f"export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=\"$MUSL_CROSS/bin/x86_64-linux-musl-gcc\"\n"
        f"export RUSTFLAGS='-C target-feature=+crt-static -C link-arg=-static'\n"
        f"cd '{WSL_REPO}'\n"
        f"cargo build --locked --release --target {TARGET} -p coop-server -j 6\n"
        f"src='{WSL_TARGET_DIR}/{TARGET}/release/coop-server'\n"
        f"cp -f \"$src\" '{WSL_OUT_ELF}'\n"
        f"strip --strip-all '{WSL_OUT_ELF}'\n"
        f"chmod 0755 '{WSL_OUT_ELF}'\n"
    )
    print(f"[build] Starting WSL2 {TARGET} build (caches under .cache/wsl-*)...", flush=True)
    proc = subprocess.run(
        ["wsl.exe", "-d", WSL_DISTRO, "-u", "root", "--exec", "bash", "-c", cache_script],
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"WSL2 build failed with exit code {proc.returncode}")
    sha = hashlib.sha256(OUT_ELF.read_bytes()).hexdigest()
    OUT_SHA.write_text(f"{sha}  {OUT_ELF.name}\n", encoding="utf-8")
    print(f"[build] Output: {OUT_ELF} ({OUT_ELF.stat().st_size} bytes)", flush=True)
    print(f"[build] SHA-256: {sha}", flush=True)


def verify_elf() -> dict[str, str]:
    if not OUT_ELF.is_file():
        raise FileNotFoundError(f"Missing ELF output: {OUT_ELF}")
    sha = hashlib.sha256(OUT_ELF.read_bytes()).hexdigest()
    size = OUT_ELF.stat().st_size
    file_out = run_wsl(f"file '{WSL_OUT_ELF}'").stdout.decode("utf-8", errors="replace").strip()
    readelf_out = run_wsl(f"readelf -l '{WSL_OUT_ELF}'").stdout.decode("utf-8", errors="replace").strip()
    ldd_proc = run_wsl(f"ldd '{WSL_OUT_ELF}'", check=False)
    ldd_out = (ldd_proc.stdout + ldd_proc.stderr).decode("utf-8", errors="replace").strip()
    ver_out = run_wsl(f"'{WSL_OUT_ELF}' --version").stdout.decode("utf-8", errors="replace").strip()

    assert "ELF 64-bit LSB" in file_out and "x86-64" in file_out, f"Unexpected file output: {file_out}"
    assert "INTERP" not in readelf_out and "PT_INTERP" not in readelf_out, (
        f"Found dynamic INTERP header in readelf -l:\n{readelf_out}"
    )
    assert ("not a dynamic executable" in ldd_out.lower()) or ("statically linked" in ldd_out.lower()), (
        f"Unexpected ldd output: {ldd_out}"
    )
    assert "0.2.0" in ver_out, f"Expected version 0.2.0, got: {ver_out}"

    print(f"[verify-elf] PASS: {file_out}")
    print(f"[verify-elf] size={size} sha256={sha}")
    print(f"[verify-elf] ldd: {ldd_out}")
    print(f"[verify-elf] --version: {ver_out}")
    return {"file": file_out, "readelf_l": readelf_out, "ldd": ldd_out, "version": ver_out, "sha256": sha, "size": str(size)}


def _http_readiness(host: str, port: int, challenge: str, secret: str, env_id: str) -> tuple[int, dict[str, object]]:
    url = f"http://{host}:{port}/api/desktop/readiness"
    req = urllib.request.Request(url, headers={"x-coop-readiness-challenge": challenge})
    with urllib.request.urlopen(req, timeout=3.0) as resp:
        body = json.loads(resp.read().decode("utf-8"))
        message = f"coop-desktop-readiness:v1:{challenge}".encode("utf-8")
        expected = hmac.new(secret.encode("utf-8"), message, hashlib.sha256).hexdigest()
        assert resp.status == 200, f"Unexpected status {resp.status}"
        assert body.get("ready") is True, f"Not ready: {body}"
        assert body.get("environmentId") == env_id, f"Env mismatch: {body}"
        if not hmac.compare_digest(str(body.get("proof")), expected):
            raise RuntimeError("Readiness proof mismatch")
        return resp.status, body


def verify_wsl() -> dict[str, object]:
    elf_bytes = OUT_ELF.read_bytes()
    sha = hashlib.sha256(elf_bytes).hexdigest()
    remote_bin = f"{VERIFY_ROOT}/bin/coop-server-{sha}"
    home_dir = f"{VERIFY_ROOT}/home"
    pid_file = f"{VERIFY_ROOT}/server.pid"

    stage_script = (
        f"set -euo pipefail; umask 077; mkdir '{VERIFY_ROOT}'; "
        f"mkdir -p '{VERIFY_ROOT}/bin' '{home_dir}'; "
        f"tmp='{remote_bin}.tmp.$$'; cat > \"$tmp\"; "
        f"got=$(sha256sum \"$tmp\" | awk '{{print $1}}'); "
        f"[ \"$got\" = \"{sha}\" ] || {{ rm -f \"$tmp\"; exit 22; }}; "
        f"chmod 0700 \"$tmp\"; mv -f \"$tmp\" '{remote_bin}'"
    )
    run_wsl(stage_script, user="root", input_bytes=elf_bytes)
    print(f"[verify-wsl] Staged {len(elf_bytes)} bytes -> {remote_bin}", flush=True)

    token = secrets.token_hex(16)
    secret = secrets.token_hex(32)
    bootstrap = {
        "mode": "desktop", "noBrowser": True, "port": 0,
        "coopHome": home_dir, "host": "127.0.0.1",
        "desktopBootstrapToken": token,
        "desktopBootstrapSecret": secret,
        "desktopReadinessSecret": secret,
        "desktopMobileAccess": False,
        "tailscaleServeEnabled": False,
    }
    launch_script = (
        f"set -euo pipefail; echo $$ > '{pid_file}'; "
        f"exec env -i HOME='{home_dir}' TMPDIR='{VERIFY_ROOT}' PATH=/usr/bin:/bin '{remote_bin}' --bootstrap-fd 0"
    )
    proc = subprocess.Popen(
        ["wsl.exe", "-d", WSL_DISTRO, "-u", "root", "--exec", "bash", "-c", launch_script],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        assert proc.stdin is not None and proc.stdout is not None
        proc.stdin.write((json.dumps(bootstrap) + "\n").encode("utf-8"))
        proc.stdin.flush()
        ready_line = proc.stdout.readline().decode("utf-8", errors="replace").strip()
        if not ready_line:
            err = (proc.stderr.read() if proc.stderr else b"").decode("utf-8", errors="replace")
            raise RuntimeError(f"No serverReady frame received; stderr={err}")
        ready = json.loads(ready_line)
        assert ready.get("type") == "serverReady", f"Unexpected frame: {ready}"
        port = int(ready["port"])
        env_id = str(ready["environmentId"])

        challenge = secrets.token_hex(16)
        hosts = ["127.0.0.1"]
        wsl_ips = run_wsl("hostname -I", check=False).stdout.decode("utf-8", errors="replace").split()
        hosts.extend(ip for ip in wsl_ips if ip and ip not in hosts)

        last_err: Exception | None = None
        hit: tuple[str, int, dict[str, object]] | None = None
        for _ in range(20):
            for host in hosts:
                try:
                    status, body = _http_readiness(host, port, challenge, secret, env_id)
                    hit = (host, status, body)
                    break
                except (urllib.error.URLError, TimeoutError, OSError) as exc:
                    last_err = exc
            if hit is not None:
                break
            time.sleep(0.15)
        if hit is None:
            raise RuntimeError(f"Readiness check failed on {hosts}:{port}: {last_err}")

        pid_text = run_wsl(f"cat '{pid_file}'").stdout.decode("utf-8", errors="replace").strip()
        pid = int(pid_text)
        print(f"[verify-wsl] PASS pid={pid} host={hit[0]}:{port} status={hit[1]} env={env_id}", flush=True)
        return {"sha256": sha, "remote_bin": remote_bin, "pid": pid, "host": hit[0], "port": port, "status": hit[1], "ready_frame": ready, "readiness_body": hit[2]}
    finally:
        kill_out = run_wsl(
            f"if [ -f '{pid_file}' ]; then p=$(cat '{pid_file}'); "
            f"if [ -n \"$p\" ] && kill -0 \"$p\" 2>/dev/null; then kill -TERM \"$p\" 2>/dev/null || true; fi; fi",
            check=False,
        )
        _ = kill_out
        try:
            proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)
        run_wsl(f"rm -rf '{VERIFY_ROOT}'", check=False)
        print(f"[verify-wsl] Cleaned up PID and removed {VERIFY_ROOT}", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", action="store_true", help="Build and strip static musl ELF via WSL2")
    parser.add_argument("--verify-elf", action="store_true", help="Verify ELF purity and --version")
    parser.add_argument("--verify-wsl", action="store_true", help="Run live Windows->WSL2 push and handshake")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Verification requires Python assertions enabled.")
    if not (args.build or args.verify_elf or args.verify_wsl):
        args.build = True
        args.verify_elf = True
    if args.build:
        build_elf()
    if args.verify_elf:
        verify_elf()
    if args.verify_wsl:
        verify_wsl()
    return 0


if __name__ == "__main__":
    sys.exit(main())
