# Architecture

> This page includes details of the earlier implementation. For v0.2.0, see the
> [repository map](../../CODEBASE_MAP.md).

Co-op Code PRO keeps execution in the environment that owns the workspace. Web, native desktop, and
mobile clients control it over authenticated RPC. A remote client must never substitute its own
filesystem, provider credentials, or machine state for the environment's. The native desktop host
([`coop-desktop`](../../core/bins/coop-desktop/src/main.rs)) supervises a local headless
[`coop-server`](../../core/bins/coop-server/src/main.rs), and its WebView2 UI follows the same
boundary.

For the full 5-layer Rust workspace (`L0`–`L4` under `core/crates/*` and `core/bins/*`), C++20
static libraries, and fault-localization index, see [`CODEBASE_MAP.md`](../../CODEBASE_MAP.md).

## Ownership boundaries

Provider processes, terminals, Git, and project files belong to the Rust server
(`core/crates/coop-server-runtime`, `core/crates/coop-server-gateway`, and `L1`/`L2` domain crates).
Shared client connection and domain state belongs in `packages/client-runtime`; clients supply
platform services and UI. Keeping that logic shared prevents reconnect and multi-environment
behavior from diverging across web, desktop, and mobile. See
[connection runtime](./connection-runtime.md) and [remote environments](./remote.md).

The [RPC contract](../../packages/contracts/src/rpc.ts) and its generated Rust bindings in
[`coop-contracts`](../../core/crates/coop-contracts/src/lib.rs) (`cargo xtask contracts`) define the
boundary between independently versioned clients and servers. Subscriptions send the state a client
needs, so a client viewing one thread does not pay for every thread's history. Authentication of a
socket does not authorize every method on it. See [environment auth](./environment-auth.md).

### Pull request linking compatibility

Every protocol-2 environment advertises `threadPullRequests`. Once an environment's server config
has loaded, clients use persisted `pullRequests[]`, multi-link commands, stack UI, and reverse thread
lookup. Before that, they hide linking actions.

Environments keep advertising `threadPullRequestLinking`, accepting legacy metadata commands, and
emitting the derived `linkedPullRequest` field, because older clients still read them. That
hostless field includes only links in the thread project's own repository. Retain the legacy wire
fields, projection column, and replay support.

Provider-specific behavior belongs behind an adapter. Orchestration works with normalized commands
and events, so adding a provider should not require branches throughout the domain or clients.
See [provider constraints](./providers.md).

## Settings ownership

Client preferences stay in the current client; environment defaults and project overrides stay
on their owning server. The web and desktop settings target is URL state, resolved against current
connections and project membership. An unavailable target must not fall back to another environment.
**All environments** is an explicit bulk edit of connected, loaded servers, not a durable global
default or a promise to synchronize offline or future environments. Project-group targets similarly
select known environment-local checkouts; the group itself does not store inherited defaults.

## Durable intent and side effects

Orchestration state is decided as events, and projections are the source of truth once they apply
them. The pure in-memory [`OrchestratorDecider`](../../core/crates/coop-orchestrator/src/decider/mod.rs)
(`L2`) computes domain events deterministically without performing provider or filesystem work.
[`EventSink`](../../core/crates/coop-server-runtime/src/event_sink.rs) (`L3`, backed by
`core/crates/coop-sqlite`) serializes commands and commits events, persisted projections, the
accepted command receipt, and `orchestration_v2_effect_outbox` rows in one SQLite WAL transaction.
Subscribers receive live deltas after that commit. This keeps command retries idempotent and
prevents a persisted projection from getting ahead of the event log.

[`EffectWorkerPool`](../../core/crates/coop-server-runtime/src/effect_worker.rs) (backed by
[`effect_outbox_store.rs`](../../core/crates/coop-server-runtime/src/effect_outbox_store.rs)) claims
outbox effects with fenced leases and performs side effects after intent has been recorded, then
feeds outcomes back into orchestration. A command acknowledgement therefore means the intent
committed, not that the provider, checkpoint, or other follow-up work finished. Keep external I/O
out of command decisions and the database transaction. Effects tied to a lost provider process
cannot simply replay; recovery retires them before admitting new work.

The event log and outbox only keep what live readers need for reconnect replay, idempotency, and
bounded recovery. Outbox retention pruning ([`outbox.rs`](../../core/crates/coop-orchestrator/src/outbox.rs))
and SQLite maintenance ([`maintenance.rs`](../../core/crates/coop-sqlite/src/maintenance.rs)) bound
on-disk history while preserving each stream's newest event (high-water marks, stream versions,
snapshot sequences), `thread.created`, active run updates, and prompt anchors referenced by retained
subagent rows. A client whose cursor falls behind retained history resumes from a snapshot; an idle
thread's cursor resumes without one. V2 command receipts stay for idempotency so retries are still
deduplicated even after older events are pruned.

Retained events must remain decodable on replay. Changing a schema affects old environments at
startup as well as live RPC traffic. Compatibility work must account for stored history, not just
what the newest client sends.

## Turn completion and checkpoints

A provider turn ending and its follow-up work settling are separate milestones. Orchestration
records provider turn and run state independently from post-turn recovery and cleanup
([`run_recovery.rs`](../../core/crates/coop-server-runtime/src/run_recovery.rs) and
[`provider_execution/maintenance.rs`](../../core/crates/coop-server-runtime/src/provider_execution/maintenance.rs)).
A late checkpoint or diff must not extend the recorded provider duration or keep the client showing
provider work as active. PR discovery after completion also checks that the checkout still matches
the thread's non-default branch and that a newer run is not active.

[Checkpoints](../../core/crates/coop-vcs/src/checkpoint.rs) use hidden Git refs (via isolated
`GIT_INDEX_FILE` capture) to snapshot workspace state without adding commits to the user's branch.
A revert ([`commit_tx/rollback.rs`](../../core/crates/coop-server-runtime/src/commit_tx/rollback.rs))
coordinates workspace state with the provider conversation. A provider that cannot roll back its
conversation must reject that operation before changing the filesystem.

Thread settlement is server-owned. The
[settlement commit handler](../../core/crates/coop-server-runtime/src/commit_tx/settle.rs) and
[`PrWatchEngine`](../../core/crates/coop-scm/src/watch_review.rs) evaluate PR and inactivity state
without a connected client. Merge notifications invalidate cached PR state and trigger a check, and
forges declare CLI close commands in `changeRequestCloseCommand` so merges performed outside Co-op
Code (such as an agent running `gh pr merge`) still trigger open-link refresh. The guarded
`thread.auto-settle` command rejects newer activity, explicit settlement overrides, and live or
blocked work. It records the activity timestamp for stable sorting and detaches idle provider
sessions. Clients render the persisted result; they do not derive settlement from their own clocks
or PR caches.

## Waiting for asynchronous work

Tests use drainable workers to wait until both the
queue and its current item have finished. An empty queue alone does not prove the worker is idle.

V2 tests also drain the effect worker or await a specific persisted event or receipt. Test signals
are separate from the durable command receipts that make dispatch idempotent. Production behavior
must use persisted state and events, not test instrumentation or assumptions about elapsed time.

## Native desktop host and FFI boundaries

Electron and Node.js native addons are retired in Co-op Code PRO. The native desktop binary
([`core/bins/coop-desktop`](../../core/bins/coop-desktop/src/main.rs)) is a thin `L4` Win32
Per-Monitor V2 DPI host embedding static in-process WebView2, exposing 141 typed IPC channels over
[`window.desktopBridge`](../../core/bins/coop-desktop/src/bridge_script.rs), and optionally hosting
an Ed25519-signed CEF 135 off-screen sidecar (`extensions/embedded-browser-cef/`) over
`--remote-debugging-pipe` with zero TCP debugging ports.

OS capture, Snap Layouts, WebView2 hosting, and Whisper speech recognition live in C++20 static
libraries under `native-cpp/{os-capture,speech-engine}` linked only by their dedicated `L1` FFI
crates (`coop-ffi-desktop-os`, `coop-ffi-speech`). Production screen recording currently uses the
`ffmpeg` CLI; `native-cpp/media-recorder` is a standalone unlinked C++20 module with its own CTest
suite (`recorder_smoke_test`) and is not linked into Rust binaries. Every `extern "C"` entrypoint,
Win32 `WNDPROC`, WebView2 COM callback, and CEF handler enforces a `noexcept` + `try/catch`
exception firewall. `coop-server`, `coop-server-runtime`, and `coop-server-gateway` never depend on
desktop or GUI crates, as verified by `cargo xtask arch`.

See [`CODEBASE_MAP.md`](../../CODEBASE_MAP.md) for the full 5-layer DAG, the
[glossary](./glossary.md) for shared terms, and the
[development runbook](../operations/development.md) for setup and checks.
