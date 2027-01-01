# Co-op Code PRO — Engineering Guidelines

Local-first Rust 2024 (`core/bins/coop-server`, `core/bins/coop-desktop`, `core/crates/*`), C++20 (`native-cpp/*`, `extensions/embedded-browser-cef`), and React/Vite (`apps/web`) coding-agent platform. See [`CODEBASE_MAP.md`](CODEBASE_MAP.md) for machine-verified ledgers (`cargo xtask arch`, `cargo xtask contracts`).

## Core Design Judgments

1. **Zero Idle Power**: No polling timers when idle (`tokio::sync::Notify` + `sleep_until`); suspend WebView2/CEF frame pumps and gate infinite CSS animations (`visibleAnimation.ts`) when minimized or hidden; keep buffers bounded and SQLite queries indexed.
2. **Loopback-First Security**: Bind `127.0.0.1` by default, enforce `OriginSecurityPolicy` pre-auth on `/mcp`, and never open TCP `--remote-debugging-port` (use in-process COM or `--remote-debugging-pipe` only).

## Hard Safety Redlines

- **Never touch live user data**: `%USERPROFILE%\.coop-code` (`~/.coop-code`), `%APPDATA%`, and `C:\Program Files\coop-code` belong to the user's real installation. Always pass an explicit isolated `--home-dir` (e.g. under `std::env::temp_dir()`) in tests and verification.
- **Never kill processes by broad name/path**: Terminate only tracked child PIDs or verified Win32 Job Objects.
- **Never bake `localhost` into web bundles**: Keep `VITE_HTTP_URL` / `VITE_WS_URL` unset in dev builds so single-origin proxying and remote/tunnel clients keep working.
- **Strict TS typing**: Prefer inferred TS types and never use `any`.

## Hit Every Surface (Cross-Cutting Changes)

Before calling a feature or refactor complete, verify every affected surface:

1. **Entry points**: Chat view, Settings, command palette, native context menu, keyboard shortcuts.
2. **Clients**: Web browser and native Desktop (`window.desktopBridge` + platform fallbacks).
3. **Providers**: Explicit decision across all built-in drivers in [`provider_registry.rs`](core/crates/coop-server-runtime/src/provider_registry.rs) plus custom multi-instance configs (`instanceId -> driver_kind` & isolated `homePath`).
4. **Agents & Scheduled Tasks**: Route UI-exposed capabilities through domain services so MCP tools and scheduled tasks execute the same code paths.
5. **Contracts & Scopes**: Update `packages/contracts`, regenerate `coop-contracts` (`cargo xtask contracts generate`), enforce `CLIENT_GUARDED_RPC_SCOPES` on client and gateway (`rpc_permissions.rs`), and keep `docs/architecture-audit/*.tsv` in sync.
6. **Reverse States & Modes**: Pair every action with its reverse (snooze/unsnooze, minimize/restore, attach/detach) and verify loopback, remote/SSH, and Tailscale modes.
7. **Locales**: Update user-facing strings across locales (`vp --filter @coop-code/web run i18n:generate` and `vp run i18n:check`).

## Verification Gates

- **One-click self-check**: `vp run verify:all` (runs `cargo xtask arch` + `cargo xtask contracts check` + `cargo xtask contracts generate --check` + `vp run i18n:check` + `vp run check:changed`).
- **Rust**: `cargo test --workspace` (or `cargo test -p <crate>`) and `cargo clippy --workspace --all-targets`.
- **Native C++20 / CEF**: CMake Release build + `ctest --output-on-failure` in `native-cpp/` and `extensions/embedded-browser-cef/`.
- **Frontend**: `vp run typecheck`, `vp test run <files>`, `vp run i18n:check`.
