"""Inspect the archive layout without requiring CEF or a signing key."""

import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

try:
    from compression.zstd import decompress
except ImportError:
    try:
        from zstandard import ZstdDecompressor
    except ImportError:
        sys.exit(77)

    def decompress(data):
        with ZstdDecompressor().stream_reader(io.BytesIO(data)) as reader:
            return reader.read()


def package(root, target, *flags, env_dir=None):
    binary = root / "sidecar"
    binary.write_bytes(b"test executable")
    env = os.environ.copy()
    env.pop("COOP_EXT_SIGNING_KEY_FILE", None)
    real_home = Path.home()
    if "CARGO_HOME" not in env and (real_home / ".cargo").is_dir():
        env["CARGO_HOME"] = str(real_home / ".cargo")
    if "RUSTUP_HOME" not in env and (real_home / ".rustup").is_dir():
        env["RUSTUP_HOME"] = str(real_home / ".rustup")
    env["HOME"] = env["USERPROFILE"] = str(root.resolve())
    env.pop("CEF_RUNTIME_DIR", None)
    if env_dir:
        env["CEF_RUNTIME_DIR"] = str(env_dir)
    result = subprocess.check_output([
        sys.executable, "-B", sys.argv[1], "--binary", binary, "--out-dir", root / "out",
        "--os", target, "--entry-binary", "nested/app", "--json", "--version", "0.2.0",
        "--download-url", "https://example.org/archive", *flags,
    ], env=env, stderr=subprocess.PIPE)
    summary = json.loads(result)
    manifest = json.loads(Path(summary["manifest_path"]).read_bytes())
    assert manifest["archive_sha256"] == summary["archive_sha256"]
    assert manifest["protocolVersion"] == 1 and manifest["min_host_version"] == "0.2.0"
    assert manifest["download_urls"] == ["https://example.org/archive"]
    raw = decompress(Path(summary["archive_path"]).read_bytes())
    with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
        assert archive.getmember("nested/app").mode == 0o755
        entries = {m.name: (archive.extractfile(m).read(), m.mode) for m in archive}
    return manifest["runtime_mode"], entries


with tempfile.TemporaryDirectory(dir=".") as tmp:
    root = Path(tmp)
    mode, files = package(root, "windows")
    assert mode == "standalone-sidecar" and list(files) == ["nested/app"]
    sdk = root / "sdk"
    resources = sdk / "Resources"
    (resources / "locales").mkdir(parents=True)
    (sdk / "Release").mkdir()
    libs = ["libcef.dll", "chrome_elf.dll", "d3dcompiler_47.dll", "libEGL.dll",
            "libGLESv2.dll", "vk_swiftshader.dll", "vk_swiftshader_icd.json",
            "v8_context_snapshot.bin"]
    data = ["icudtl.dat", "resources.pak", "chrome_100_percent.pak", "chrome_200_percent.pak",
            "locales/en-US.pak", "locales/zh-CN.pak"]
    for name in libs:
        (sdk / "Release" / name).write_bytes(name.encode())
    for name in data:
        (resources / name).write_bytes(name.encode())
    (sdk / "unrelated.txt").write_bytes(b"unrelated")
    for extra in ("locales/fr.pak", "injected.pak", "evil_helper.exe", "libEGL.fake"):
        (resources / extra).write_bytes(b"extra")
    mode, files = package(root, "windows", "--cef-runtime-dir", sdk,
                          "--extra-file", f"{root / 'sidecar'}=extra", env_dir=root / "missing")
    assert mode == "full-cef-sdk" and "extra" in files and "nested/unrelated.txt" not in files
    for name in libs + data:
        assert files[f"nested/{name}"][0] == name.encode()
    assert set(files) == {"nested/app", "extra"} | {"nested/" + n for n in libs + data}
    for path in [*(resources / n for n in data), *(sdk / "Release" / n for n in libs)]:
        path.unlink()
        try:
            package(root, "windows", "--cef-runtime-dir", sdk)
        except subprocess.CalledProcessError as error:
            assert path.name.encode() in error.stderr
        else:
            raise AssertionError(f"missing {path} was accepted")
        path.write_bytes(b"restored")
    for name in ["libcef.so", "chrome-sandbox", "libvk_swiftshader.so", "libvulkan.so.1",
                 "libGLESv2.so", "libEGL.so", "v8_context_snapshot.bin", "vk_swiftshader_icd.json"]:
        (resources / name).write_bytes(name.encode())
    mode, files = package(root, "linux", env_dir=resources)
    assert mode == "full-cef-sdk" and files["nested/chrome-sandbox"][1] == 0o755
    assert "nested/libcef.so" in files and "nested/libvk_swiftshader.so" in files
    assert "nested/libvulkan.so.1" in files and "nested/locales/en-US.pak" in files
