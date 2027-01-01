# CODEBASE_MAP.md — Authoritative Source-of-Truth Index

Machine-verified architecture ledgers replace hand-maintained module tables. Inspect the live sources directly:

- **Rust 5-layer DAG (`L0`–`L4`) & allowed edges**: [`Cargo.toml`](Cargo.toml), [`core/xtask/src/arch.rs`](core/xtask/src/arch.rs), [`docs/architecture-audit/rust-edges.tsv`](docs/architecture-audit/rust-edges.tsv)
- **C++20 static libraries & CEF sidecar boundaries**: [`CMakeLists.txt`](CMakeLists.txt), [`native-cpp/`](native-cpp/), [`extensions/embedded-browser-cef/`](extensions/embedded-browser-cef/), [`docs/architecture-audit/cmake.tsv`](docs/architecture-audit/cmake.tsv)
- **Contracts (58 HTTP / 221 WS / 142 IPC / 101 MCP)**: [`packages/contracts/`](packages/contracts/), [`core/crates/coop-contracts/ir/contracts-ir.json`](core/crates/coop-contracts/ir/contracts-ir.json), [`docs/architecture-audit/`](docs/architecture-audit/)
- **Frontend SPA & shared TS packages**: [`apps/web/`](apps/web/), [`packages/client-runtime/`](packages/client-runtime/), [`packages/shared/`](packages/shared/), [`oxlint-plugin-coop/`](oxlint-plugin-coop/)
- **Packaging & installers (NSIS / Linux musl / CEF)**: [`packaging/windows/`](packaging/windows/), [`packaging/linux/`](packaging/linux/), [`scripts/build-release-v0.2.0.py`](scripts/build-release-v0.2.0.py), [`core/xtask/src/package.rs`](core/xtask/src/package.rs)
- **Windows home resolution (in-place reuse)**: [`core/crates/coop-sqlite/src/lib.rs`](core/crates/coop-sqlite/src/lib.rs), [`core/crates/coop-sqlite/src/home_resolution.rs`](core/crates/coop-sqlite/src/home_resolution.rs), [`core/crates/coop-sqlite/src/owner_lock.rs`](core/crates/coop-sqlite/src/owner_lock.rs), [`core/bins/coop-desktop/src/legacy_home.rs`](core/bins/coop-desktop/src/legacy_home.rs), [`core/bins/coop-desktop/src/boot_paths.rs`](core/bins/coop-desktop/src/boot_paths.rs), [`core/bins/coop-server/src/home_compat.rs`](core/bins/coop-server/src/home_compat.rs)

Desktop IPC channel names and sentinels live in [desktopIpcChannels.json](packages/contracts/desktopIpcChannels.json).
After changing them, update [the IPC ledger](docs/architecture-audit/ipc.tsv) and run `cargo xtask contracts generate`.

## Windows Home Resolution

Desktop ([`legacy_home.rs`](core/bins/coop-desktop/src/legacy_home.rs), [`boot_paths.rs`](core/bins/coop-desktop/src/boot_paths.rs)) and server ([`home_compat.rs`](core/bins/coop-server/src/home_compat.rs)) share [`home_resolution.rs`](core/crates/coop-sqlite/src/home_resolution.rs):
`resolve_default_home_dir_from` resolves read-only via [in-place profile ranking](core/crates/coop-sqlite/src/profile_migration.rs) and [owner locking](core/crates/coop-sqlite/src/owner_lock.rs);
only `prepare_default_home_from` atomically pins an adopted home in `home-pointer.json` under `home-pointer.lock`.
See [Windows upgrade behavior](docs/user/install.md#data-directory-and-upgrading)
and [startup ordering](docs/operations/development.md#native-binary-default-home-resolution-windows).

## Verification Commands

- Architecture DAG, LOC cap, FFI & hygiene: `cargo xtask arch`
- Contract ledger parity: `cargo xtask contracts check`
- TS→Rust contract codegen drift: `cargo xtask contracts generate --check`
- Installer inputs & release artifact verification: `cargo xtask package` (add `--artifacts` to require `dist/release-v0.2.0/`)
- Unified local gate: `vp run verify:all`
