"""Browse shared files in Chromium using the real Mobile Access pairing link.

python -B scripts/approval-journey/mobile_browser.py target/release/coop-server.exe --home-dir .tmp/mobile-browser
"""
import argparse
import base64
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec

from mobile_gateway import EXCHANGE, LOGIN, ORIGIN, TAILNET, gateway
from mobile_outputs import FILES, checkout, fixture
from run import ROOT, browser_env, seed


def certificate():
    """Keep the key in memory and trust only this SPKI in the child browser."""
    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, TAILNET)])
    now = datetime.now(timezone.utc)
    cert = (x509.CertificateBuilder()
            .subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now - timedelta(minutes=1))
            .not_valid_after(now + timedelta(minutes=15))
            .add_extension(x509.SubjectAlternativeName([x509.DNSName(TAILNET)]), critical=False)
            .sign(key, hashes.SHA256()))
    spki = key.public_key().public_bytes(serialization.Encoding.DER,
                                        serialization.PublicFormat.SubjectPublicKeyInfo)
    pem = serialization.Encoding.PEM
    return dict(cert=cert.public_bytes(pem).decode(),
                key=key.private_bytes(pem, serialization.PrivateFormat.PKCS8,
                                      serialization.NoEncryption()).decode(),
                pin=base64.b64encode(hashlib.sha256(spki).digest()).decode())


def isolated_env(sandbox):
    env = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC", "PATHEXT")
           if k in os.environ}
    for key in ("TEMP", "TMP", "TMPDIR", "APPDATA", "LOCALAPPDATA", "HOME", "USERPROFILE",
                "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "COOP_CODE_HOME"):
        env[key] = str(sandbox)
    browser_env(env)
    if os.name == "nt":
        profile = Path(env["USERPROFILE"])
        env.update(HOMEDRIVE=profile.drive, HOMEPATH=str(profile)[len(profile.drive):])
    return env


def exercise(server, sandbox):
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Node.js is required for Playwright")
    env = isolated_env(sandbox)
    home, project = sandbox / "home", sandbox / "main project"
    home.mkdir()
    # The Git fixture inherits the launcher environment. Limit it to local tools
    # and this run's profile, just like the separately bootstrapped gateway.
    git = shutil.which("git")
    if not git:
        raise RuntimeError("Git is required for the shared checkout")
    previous = os.environ.copy()
    try:
        os.environ.clear()
        os.environ.update(env, PATH=str(Path(git).parent))
        fixture(project)
    finally:
        os.environ.clear()
        os.environ.update(previous)
    with gateway(server, home, with_git=True) as desktop:
        seed(f"ws://{desktop.address}/ws?orchestrationProtocol=2", desktop.token, project, "D")
        worktree = checkout(desktop).resolve(strict=True)
        assert worktree.is_relative_to(home / "worktrees")
        desktop.command("project", path=None)

        # Give the same paths different contents so crossing roots cannot pass unnoticed.
        (worktree / ".gitignore").write_bytes(b".env\ncheckout-only\n")
        text = "输出 file.txt"
        assert (project / text).stat().st_size > 1024 * 1024
        (worktree / text).write_bytes((b"w" * 127 + b"\n") * 8192)
        (worktree / "pixel.png").write_bytes(base64.b64decode(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="))
        with (worktree / "large.pdf").open("wb") as large:
            large.write(b"%PDF-1.7\n")
            large.truncate(16 * 1024 * 1024 + 1)

        config = dict(port=desktop.port, origin=ORIGIN, login=LOGIN, tls=certificate(),
                      credential=desktop.credential(), exchange=EXCHANGE, files=FILES,
                      project=str(project), worktree=str(worktree), text=text)
        subprocess.run([node, str(Path(__file__).with_suffix(".mjs").resolve())],
                       input=json.dumps(config).encode(), cwd=sandbox, env=env, check=True,
                       timeout=180, creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--home-dir", required=True, type=Path)
    args = parser.parse_args()
    base = args.home_dir.resolve()
    if not __debug__ or not base.is_relative_to(ROOT / ".tmp"):
        parser.error("Use assertions and a workspace .tmp directory")
    (ROOT / "apps/web/dist/index.html").resolve(strict=True)
    base.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=base, prefix="browser-") as folder:
        exercise(args.server.resolve(strict=True), Path(folder).resolve())
