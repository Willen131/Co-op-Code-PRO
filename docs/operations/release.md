# Building Co-op Code for distribution

Co-op Code PRO `v0.2.0` ships native Rust (Edition 2024) and C++20 static binaries without Electron or a bundled Node.js runtime. Release assembly is driven by [`scripts/build-release-v0.2.0.py`](../../scripts/build-release-v0.2.0.py), native NSIS scripts under [`packaging/windows/`](../../packaging/windows/), and `cargo xtask`.

## Windows

Install Rust (Edition 2024), CMake 3.24+, Ninja, MinGW-w64 GCC 14+ (or MSVC 2022), Python 3.11+, Vite+ (`vp`), and NSIS (`makensis.exe` with the x86-unicode `WinShell.dll` plugin).

1. Build the production web bundle without source maps:

```powershell
vp install --frozen-lockfile
$env:COOP_CODE_WEB_SOURCEMAP = '0'
vp run --filter @coop-code/web build
```

2. Build the native Rust binaries (`coop-desktop.exe` and `coop-server.exe`):

```powershell
cargo build --locked --release -p coop-server -p coop-desktop
```

3. Assemble the NSIS installer (`Co-op-Code-0.2.0-windows-x64-setup.exe`), portable archives (`.zip` and `.tar.xz`), `SHA256SUMS.txt`, and `release-manifest-v0.2.0.json` into `dist/release-v0.2.0/` (override via `COOP_RELEASE_DIR`):

```powershell
python scripts/build-release-v0.2.0.py --assemble
```

The NSIS script ([`packaging/windows/coop-code-installer.nsi`](../../packaging/windows/coop-code-installer.nsi)) builds a Unicode solid-LZMA installer supporting 11 languages, per-user or per-machine scope, scoped termination of running processes inside `$INSTDIR`, cleanup of legacy Electron files, and in-place preservation of user profiles. Installers are unsigned unless signed separately by the distributor.

4. Verify release staging rules, installer upgrade/uninstall behavior in an isolated sandbox, and release metadata:

```powershell
python -m unittest packaging/test_release.py
python scripts/build-release-v0.2.0.py --verify-sandbox
cargo xtask package --artifacts
```

`packaging/test_release.py` runs offline unit tests for staging layout, checksums, and forbidden-artifact checks without compiling or running an installer.

Pass `--bundle-linux` to `scripts/build-release-v0.2.0.py --assemble` only when embedding `coop-server-linux-x86_64-musl` inside the Windows package. Agent CLIs are installed and authenticated separately on the recipient's machine.

## Linux headless server (`x86_64-musl`)

Build the static `x86_64-unknown-linux-musl` `coop-server` binary (or use `cargo xtask linux-payload` / `scripts/build-linux-payload.py`), then create the deterministic `.tar.zst` archive containing `bin/coop-server`, [`packaging/linux/coop-server.service`](../../packaging/linux/coop-server.service), and license notices:

```sh
cargo xtask release linux --binary target/x86_64-unknown-linux-musl/release/coop-server --output dist/release-v0.2.0/coop-server-0.2.0-linux-x86_64-musl.tar.zst
```

`packaging/linux/package-linux-release.py` forwards to `cargo xtask release linux`.
On Windows, `scripts/build-linux-payload.py` uses the WSL distribution named by
`COOP_WSL_DISTRO` (default `Ubuntu-22.04`).

## Optional signed CEF 135 extension

Package and Ed25519-sign the optional Chromium 135 off-screen browser sidecar (`extensions/embedded-browser-cef/`) with `cargo xtask cef package`:

```sh
cargo xtask cef package --binary <path-to-coop-cef-sidecar> --out-dir dist/extensions/embedded-browser-cef --signing-seed-env <ENV_VAR>
```

Keep `embedded-browser-win-x64.tar.zst`, `manifest.json`, and `manifest.json.sig` together for offline import or GitHub Release publishing. Use `cargo xtask release check-staging <dir>` to verify staged payloads contain no forbidden runtime or debug artifacts.
