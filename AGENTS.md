# Co-op Code PRO — Architecture & Engineering Guidelines

Co-op Code PRO is a high-performance, local-first native GUI and headless server for coding agents. A Rust 2024 Axum WebSocket/HTTP/MCP server (`core/bins/coop-server` + `core/crates/*`) wraps 11 provider runtimes (Codex, Claude Code, Cursor, Grok, OpenCode, Antigravity, Kiro, Pi, Muse Code, fx, ACP Registry) and serves both web browsers and the native Win32/WebView2 desktop host (`core/bins/coop-desktop`) with optional Ed25519-signed CEF 135 off-screen rendering (`extensions/embedded-browser-cef`) and C++20 static OS/speech/media engines (`native-cpp/*`).

> Authoritative module routing, 5-layer DAG rules, and fault localization live in [`CODEBASE_MAP.md`](CODEBASE_MAP.md) and [`docs/architecture-audit/`](docs/architecture-audit/).

## Core Properties to Preserve

1. **Open & Auditable**: Clean contracts, machine-verified architecture ledgers (`cargo xtask arch` / `cargo xtask contracts`), and zero opaque glue.
2. **Performance & Zero Idle Power**: Zero polling timers when idle (`tokio::sync::Notify` + `sleep_until`), suspended WebView2/CEF frame pumps when minimized or hidden, bounded memory/ring buffers, and `O(1)`/`O(log N)` indexed SQLite projections.
3. **Loopback-First Security**: `coop-server` binds `127.0.0.1` by default; `OriginSecurityPolicy` enforces strict host/origin checks and rejects cross-origin `/mcp` pre-auth; WebView2 and CEF never open TCP `--remote-debugging-port` (in-process COM or `--remote-debugging-pipe` only).
4. **Two Delivery Surfaces, Zero Server GUI Bloat**:
   - **Web / Headless Server**: `coop-server` (pure headless Rust binary, static `musl`-ready on Linux, zero GUI/OS windowing dependencies) serving `apps/web/dist/`.
   - **Native Desktop**: `coop-desktop` (Win32 Per-Monitor V2 DPI host + static in-process WebView2 + `window.desktopBridge` 136-channel IPC + optional signed `coop-cef-sidecar`) supervising `coop-server`.

## Strict 5-Layer Unidirectional Architecture (`L0 -> L4`)

All 28 business crates under `core/` enforce a strict downward DAG verified by `cargo xtask arch`:

- **`L0` (`coop-primitives`, `coop-contracts`)**: Pure types, IDs, wire envelopes, and generated contract tables. Zero I/O, zero `tokio`/`rusqlite`/`axum`/`std::{fs,net,process}`, zero `unsafe`.
- **`L1` (`coop-sqlite`, `coop-vcs`, `coop-pty`, `coop-process-guard`, `coop-sys-telemetry`, `coop-ffi-speech`, `coop-ffi-desktop-os`)**: Atomic system & C++20 FFI capabilities. **100% zero horizontal dependencies** between `L1` crates.
- **`L2` (`coop-orchestrator`, `coop-context-diet`, `coop-sandbox`, `coop-mcp`, `coop-scm`, `coop-preview-protocol`, `coop-provider-core`, `coop-provider-{claude,cursor,muse,codex,acp,rpc-http}`)**: Pure in-memory orchestration state machine and isolated protocol drivers. Concrete `coop-provider-*` crates depend only on `coop-provider-core` (never on sibling drivers or other `L2` crates).
- **`L3` (`coop-server-runtime`, `coop-server-gateway`, `coop-preview-engine`, `coop-extension-mgr`)**: Runtime assembly, SQLite `EventSink` + `EffectWorkerPool`, HTTP/WS/MCP gateway, and desktop-only preview/extension engines. **`coop-server-runtime` and `coop-server-gateway` must NEVER depend on `coop-ffi-desktop-os`, `coop-preview-engine`, `coop-extension-mgr`, or any GUI library.**
- **`L4` (`coop-server`, `coop-desktop`)**: Thin delivery entrypoints (`src/main.rs <= 500` LOC).

## Hard Code & Safety Redlines

1. **Zero Panic Macros in Production**: Workspace lints enforce `deny` on `unwrap_used`, `expect_used`, `todo`, `unimplemented`, `dbg_macro`, and `unsafe_op_in_unsafe_fn`. Propagate typed errors cleanly; never bypass with `#[allow(...)]`.
2. **File Size & Modularity Cap**: Every non-test Rust/C++ source file (including `.inc`) must stay `<= 600` LOC (`<= 500` LOC for `core/bins/*/src/main.rs`). Split cohesive submodules instead of cramming multiple statements onto single long lines.
3. **FFI & COM Exception Firewall**: Every C++20 `extern "C"` function, Win32 `WNDPROC`/`SUBCLASSPROC`, WebView2 COM `Invoke`, and CEF callback must prevent C++ exceptions from crossing ABI boundaries (`noexcept` + `try { ... } catch (...)` returning status codes) and guard pointers/handles via RAII.
4. **Three Ways to Hurt Yourself**:
   - **Never kill processes by broad name/path pattern** (`pkill -f`, `taskkill /IM` on shared names); only terminate tracked child PIDs or verified Win32 Job Objects.
   - **Never touch live user data**: `%USERPROFILE%\.coop-code` (`~/.coop-code`), `%APPDATA%`, and `C:\Program Files\coop-code` belong to the user's real installation. Always pass an explicit isolated `--home-dir` (e.g. under `F:\Co-op-Code-PRO-Test-Temp\` or `std::env::temp_dir()`) during tests and verification.
   - **Never bake `localhost` origins into web bundles**: Keep `VITE_HTTP_URL` / `VITE_WS_URL` unset in dev builds so single-origin proxying and remote/tunnel clients continue to work.

## Where Code Lives

- `core/` — 29-member Rust 2024 workspace:
  - `core/crates/*` — 28 layered crates (`L0`–`L3`): pure contracts, SQLite/VCS/PTY/FFI atomics, pure `coop-orchestrator` decider, 11 provider drivers, MCP/SCM engines, runtime `EventSink`/`EffectWorkerPool`, Axum gateway, and desktop preview/extension managers.
  - `core/bins/coop-server` — headless server binary (`serve`, `pair`, `doctor`, `service`).
  - `core/bins/coop-desktop` — native Win32/WebView2 desktop host (`window.desktopBridge` 136 IPC channels, system tray, native Win32 menus, Snap Layouts, optional CEF 135 OSR underlay).
  - `core/xtask` — native Rust architecture, contract, SQLite schema, CEF packaging, and release verification CLI (`cargo xtask`).
- `native-cpp/` — C++20 static libraries (`os-capture`, `speech-engine` with static `whisper.cpp`, `media-recorder`).
- `extensions/embedded-browser-cef/` — standalone C++20 CEF 135 OSR sidecar packaged as an Ed25519-signed `.tar.zst` bundle.
- `apps/web/` — React/Vite SPA shared by web browsers and the native WebView2 desktop host.
- `packages/contracts/` — Effect/Schema contract definitions (source of truth for 219 WS RPCs, 136 IPC channels, 100 MCP tools, and 58 HTTP routes; regenerate Rust bindings via `cargo xtask contracts` / contract codegen and keep `docs/architecture-audit/*.tsv` in sync).
- `packages/client-runtime/` & `packages/shared/` — shared TypeScript RPC transport, projection reducers, and client helpers (plus `packages/{provider-*,source-control-*,secret-provider-*,issue-tracker-linear}` client metadata).
- `native/libghostty-vt/` — WASM terminal VT parser resources consumed by `apps/web`.
- `packaging/` — Windows NSIS installer (`packaging/windows/`) and Linux deterministic `.tar.zst` + systemd unit (`packaging/linux/`).

## How Orchestration Works

Clients send typed WebSocket RPC frames to `coop-server-gateway`. Commands enter `coop-server-runtime`'s single-writer `EventSink` (`coop-sqlite` WAL transaction): state is loaded, `coop-orchestrator` (`OrchestratorDecider`) deterministically computes domain events without I/O, and the transaction atomically commits events, SQLite UI projections, command receipts, and `orchestration_v2_effect_outbox` rows before publishing live deltas. `EffectWorkerPool` claims outbox effects with fenced leases (starting provider CLI turns, session detach/control, delegated task stops, resource cleanups, or `coop-vcs` git checkpoints) and feeds outcomes back as commands.

## Hit Every Surface

Before calling a cross-cutting change complete, verify all affected surfaces:

1. **Entry points**: Chat view, Settings, command palette, native context menu, and keyboard shortcuts.
2. **Clients**: Web browser and native Desktop (`window.desktopBridge` + platform fallbacks).
3. **Providers**: Explicit decision across all 11 adapters (Codex, Claude, OpenCode v1/v2, Cursor, Antigravity, Grok, Kiro, Pi, Muse, fx, ACP Registry) plus custom multi-instance configurations (`instanceId -> driver_kind` & isolated `homePath`).
4. **Agents & Scheduled Tasks**: Capabilities exposed in UI should route through domain services so MCP tools and scheduled tasks execute the exact same code paths.
5. **Contracts & Scopes**: Update `packages/contracts`, regenerate `coop-contracts`, enforce `CLIENT_GUARDED_RPC_SCOPES` on both client (`createEnvironmentRpcCommand`) and gateway (`rpc_permissions.rs`), and keep `docs/architecture-audit/*.tsv` accurate.
6. **Reverse States & Connection Modes**: Pair every action with its reverse (snooze/unsnooze, minimize/restore, attach/detach) and verify local loopback, remote/SSH, and Tailscale modes.
7. **Locales**: Ship user-facing strings across locales (`vp --filter @coop-code/web run i18n:generate` and `vp run i18n:check`).

## Verification & Testing Gates

- **Rust workspace**: `cargo test --workspace` (or targeted `cargo test -p <crate>`), `cargo clippy --workspace --all-targets`, `cargo xtask arch`, and `cargo xtask contracts`.
- **Native C++20 & CEF**: CMake Release build + `ctest --output-on-failure` for `native-cpp/` and `extensions/embedded-browser-cef/`.
- **Frontend & Contracts**: `vp run typecheck` (`effect-tsgo`), `vp test run <files>`, `vp run check:changed`, and `vp run i18n:check`.
- **Deterministic Tests (Zero Sleep Polling)**:
  - Never rely on wall-clock sleeps or polling loops to pass tests; await explicit `Notify`/`Oneshot`/barrier events or deterministic outbox drains.
  - Web browser tests (`*.browser.test.tsx`) must render with `await using screen = await render(...)` from `apps/web/test/render.tsx` (`coop/require-disposable-render`) and assert via `expect.element` / `vi.waitFor`.
- **UI & Taste**:
  - `apps/web/src/components/ui` primitives own their visual variants (`shadcn/no-restyle`); place layout classes on parent containers.
  - Prefer inferred types over redundant annotations; never use `any`.
  - Default to self-explanatory code; write short comments (1–4 lines) only for non-obvious invariants, OS/COM quirks, or cross-boundary constraints (`coop/no-low-value-comments`).
  - Every React `useEffect` synchronizes with an external system (`coop/no-unreasoned-state-sync`); derive state during render and act in event handlers.
  - Gate infinite CSS animations on visibility (`visibleAnimation.ts`) so hidden or minimized windows consume 0% GPU.
