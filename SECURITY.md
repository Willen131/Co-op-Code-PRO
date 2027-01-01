# Security

To report a vulnerability privately, follow the [security reporting guide](.github/SECURITY.md).

The rest of this file is for agents and maintainers auditing Co-op Code or triaging
a report. It says who is trusted with what, which boundaries a real finding
crosses, and what is intended. The reasoning behind each boundary lives in
[environment auth](docs/internals/environment-auth.md),
[remote environments](docs/internals/remote.md). Read those before you report a
finding in their area.

## The model in one paragraph

An environment is a Co-op Code server running as an OS user. It is not a sandbox: it
runs agents and terminals with that user's privileges, on purpose. Clients get
authority by pairing, which issues a scoped session. A full-scope session is
equivalent to a shell as the server's user, because `terminal:operate` opens a
PTY and `orchestration:operate` can start a full-access agent. Security work
here is about who can get a session, what each kind of session can reach, and
whether revocation and ceilings hold. It is not about what a full session can do
once it has one.

## Principals

| Principal                                                                              | How it gets in                              | What it may do                                                                                           |
| -------------------------------------------------------------------------------------- | ------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| Anyone who reaches the port                                                            | Network                                     | Read the environment descriptor, pair with a valid one-time credential, run OAuth flows. Nothing else.   |
| Full-scope client (desktop, paired browser or phone, `coop-server pair`)               | Pairing, token exchange                     | Everything the server's OS user can do. This is the default grant.                                       |
| Narrow client                                                                          | Pairing link with explicit scopes           | Only the RPCs and routes its scopes allow. Can never widen its own grant.                                |
| MCP client (outside agent, subject `mcp-client` or `external-mcp` on `127.0.0.1:3774`) | OAuth 2.1 PKCE on `/mcp` or static Bearer   | Only `/mcp` (or external MCP's 13-tool router), within its grant, workspace roots, and mode ceiling.     |
| Linked environment (peer link)                                                         | OAuth client `coop-peer-link`               | Work it starts carries an immutable `linkOrigin` and never exceeds the access it was paired with.        |
| Agent run by Co-op Code                                                                | Thread's runtime mode and thread credential | Within its runtime mode, read-only flags, managed policy, and the MCP access declared per tool.          |
| Guest link                                                                             | HMAC token for one share                    | Read one thread and propose messages (disabled by default: `guestSharingEnabled: false`).                |
| Signed asset URL                                                                       | Minted with `filesystem:read`               | One validated attachment/asset until it expires.                                                         |
| Managed policy                                                                         | Admin-deployed file, read at startup        | Ceilings and locks (`managedPolicy.limits`) enforced for every client.                                   |
| Preview pages, HTML renders, file previews, agent output                               | Rendered by clients                         | Untrusted content. Must never run script in the app's origin or reach `window.desktopBridge` / host IPC. |

A paired Mobile Access session can change the environment’s API delegation enabled flag, read usage totals and quota snapshots, refresh usage pricing, and browse the read-only files shared by the desktop owner. These requests require the active private Tailscale mapping and a phone session. Only the local desktop control channel selects the file scope. The default root follows the desktop’s current project.

## A real finding crosses one of these

1. **No credential → session.** Any route or socket that grants access without
   a valid credential, or a pairing credential that can be redeemed twice.
2. **Scope escalation.** An RPC, HTTP route, or MCP tool that runs without the
   scope it declares; pairing or token exchange that widens a grant; an
   `mcp-client` session reaching a non-`/mcp` route; a read-only MCP grant
   calling a write tool.
3. **Mode or policy escalation.** An agent, MCP client, or peer link acting
   above its runtime-mode ceiling, `linkOrigin`, `Coop-Mode-Limit`, or managed
   policy.
4. **Guest escape.** A guest token reading another thread, acting beyond
   proposing messages, or surviving a closed or replaced share.
5. **Revocation that doesn't take effect.** A revoked session, device key,
   pairing link, or peer link that still works. The exception is documented:
   signed asset URLs last until they expire.
6. **Credential exposure.** Tokens or secrets reaching logs, traces, telemetry,
   the relay, socket URLs (outside short-lived tickets), the access read model,
   or error messages. A token sent to an address that has not answered as the
   expected environment. A token paired over HTTPS starting to travel over plain
   HTTP.
7. **Impersonation and egress.** Another process or the relay impersonating an
   environment, or endpoint discovery, previews, or webhooks used to reach
   arbitrary hosts (SSRF).
8. **Client-side code execution.** Untrusted content running script in the web
   origin, the desktop WebView2 renderer, or with access to `window.desktopBridge`
   or host IPC.
9. **Filesystem writes escaping workspace path rules.** Reads are another
   matter: `filesystem:read` is intentionally the whole account.

## Intended, not vulnerabilities

- A full-scope token gives a shell. Leaking one is serious, but the bug is the
  leak, not the shell.
- The default grant includes `access:write`, so a full session can mint more
  pairing links and sessions. They appear in Sharing & access, and "revoke all
  others" removes them.
- `filesystem:read` reads anything the server's user can read, including paths
  outside projects.
- Plain HTTP on a LAN or tailnet is the user's choice. `coop-server serve` warns when it
  advertises a non-loopback HTTP address. The iOS app allows arbitrary loads so
  it can reach these addresses.
- `OriginSecurityPolicy` enforces strict `Host` and `Origin` allowlists (no wildcard
  `access-control-allow-origin: *`) and rejects any `Origin` on `/mcp` with `403` pre-auth;
  non-browser bearer clients without an `Origin` header are permitted by design.
- An agent in full-access mode can do whatever the user can. Prompt injection
  that stays within the agent's mode is the provider's concern. One that lets
  it act above that mode is in scope (see 3).
- A compromised relay signing key can mint for linked environments. That is
  the stated trust assumption; device approval is the mitigation.
- Dev auth tokens (`AuthService::exchange_dev_auth_token`) and dev startup URLs are
  administrative by design and disabled outside development servers.
- An attacker already running code as the same OS user.

## Where enforcement lives

- Session issuance, pairing, token exchange, DPoP & Host/Origin guard:
  [`auth.rs`](core/crates/coop-server-gateway/src/auth.rs) (`auth/pairing.rs`, `auth_{schema,tickets,types}.rs`),
  [`dpop.rs`](core/crates/coop-server-gateway/src/dpop.rs),
  [`http_auth_handlers.rs`](core/crates/coop-server-gateway/src/http_auth_handlers.rs),
  [`http_pairing.rs`](core/crates/coop-server-gateway/src/http_pairing.rs),
  [`origin_guard.rs`](core/crates/coop-server-gateway/src/origin_guard.rs)
- Per-RPC scopes & mobile denies:
  [`rpc_permissions.rs`](core/crates/coop-server-gateway/src/rpc_permissions.rs) +
  [`ws_methods.rs`](core/crates/coop-contracts/src/generated/ws_methods.rs).
  [`clientRpcPermissions.ts`](packages/contracts/src/clientRpcPermissions.ts) only drives client UI and is never the boundary.
- Built-in `/mcp` OAuth 2.1 PKCE, consent & tool access:
  [`oauth_approval.rs`](core/crates/coop-server-gateway/src/oauth_approval.rs) (`oauth_approval/limits.rs`),
  [`mcp_tools/access.rs`](core/crates/coop-server-gateway/src/mcp_tools/access.rs),
  [`coop-mcp`](core/crates/coop-mcp/src/) (`oauth.rs`, `session_registry.rs`, `transport_http.rs`)
- External MCP (`127.0.0.1:3774` loopback listener & optional Tailscale Funnel):
  [`external_mcp/`](core/crates/coop-server-gateway/src/external_mcp/) (`auth.rs`, `control.rs`, `grants.rs`, `router.rs`, `workspace_access.rs`),
  [`binding.rs`](core/bins/coop-server/src/binding.rs),
  [`tailscale_funnel.rs`](core/crates/coop-server-gateway/src/tailscale_funnel.rs)
  The consent endpoint reserves a separate `local` pairing budget for direct loopback connections with a loopback `Host` and no `Forwarded`, `X-Real-IP`, `X-Forwarded-*`, or `Tailscale-*` headers; all other requests enter the `funnel` zone. For a loopback proxy, only the rightmost `X-Forwarded-For` address identifies the client; the proxy must append the actual client address.
  Public (`funnel`) attempts count against both a per-address limit and a shared limit of 30 per minute in memory. Within each trust zone (`local` and `funnel` independently), 10 failed checks lock verification for 60 seconds. The failure count and lock persist while the previous and current sets of active credentials overlap. The `local` and `funnel` failure-lock buckets persist across restarts in `<home>/userdata/pairing-rate-state.json` (private temp-file atomic write + `.lock` + no-follow TOCTOU checks), storing only SHA-256 digests of active pairing credential IDs, failure counts, and lock expiry timestamps—never raw credentials, client IPs, or sensitive request headers.
- Files, Mobile Access TOCTOU reads, signed assets, guest, worktree sync & managed policy:
  [`workspace_files.rs`](core/crates/coop-server-gateway/src/workspace_files.rs),
  [`workspace_roots.rs`](core/crates/coop-server-gateway/src/workspace_roots.rs),
  [`mobile_files.rs`](core/crates/coop-server-gateway/src/mobile_files.rs) (`mobile_files_fs.rs`, `http_desktop_handlers.rs`),
  [`attachments/assets.rs`](core/crates/coop-server-gateway/src/attachments/assets.rs),
  [`project_config.rs`](core/crates/coop-vcs/src/project_config.rs) & [`dirty_sync.rs`](core/crates/coop-vcs/src/dirty_sync.rs) (`worktreeCopyFiles` loaded only from parent local `coop-code.json`, max 32 safe repo-relative paths, no-symlink/reparse + single-hardlink checks, `<= 2 MiB`/file & `<= 32 MiB` total; external direct checkouts in [`scheduled/worktree.rs`](core/crates/coop-server-gateway/src/scheduled/worktree.rs) skip project config),
  [`storage_rpc/{cache,cleanup}.rs`](core/crates/coop-server-gateway/src/storage_rpc/cleanup.rs) & [`cleanup_refs.rs`](core/crates/coop-sandbox/src/cleanup_refs.rs) (reciprocal `.git`/worktree validation and `.catalog`/`.scope.lock` + no-follow TOCTOU checks for checkpoint-index GC),
  [`ws_rpc_settings.rs`](core/crates/coop-server-gateway/src/ws_rpc_settings.rs) & [`ws_command.rs`](core/crates/coop-server-gateway/src/ws_command.rs)
- Windows default home resolution & legacy adoption:
  [`home_resolution.rs`](core/crates/coop-sqlite/src/home_resolution.rs),
  [`owner_lock.rs`](core/crates/coop-sqlite/src/owner_lock.rs),
  [`legacy_home.rs`](core/bins/coop-desktop/src/legacy_home.rs),
  [`home_compat.rs`](core/bins/coop-server/src/home_compat.rs).
  Desktop and server share read-only `resolve_default_home_dir_from` and startup-only `prepare_default_home_from`, which pins an adopted legacy home atomically to `<pro_home>/home-pointer.json` under `home-pointer.lock` without overwriting a valid pin. Pointer reads cap size at 256 KiB and reject relative/`..` paths, symlink/reparse ancestors or targets (`FILE_FLAG_OPEN_REPARSE_POINT` on Windows), and non-regular `userdata` DB/sidecar files.
- Process guard & handle inheritance:
  [`coop-process-guard`](core/crates/coop-process-guard/src/) (`win_spawn.rs`, `win_job.rs`, `unix_guard.rs`, `linux_watch.rs`, `private_file.rs`, `browser_pipe/process.rs`).
  Windows spawns children suspended with `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (allowlisting only stdio + auxiliary pipes), `CreateJobObjectW` (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), and owner-only DACL temp files. Unix/Linux uses `setpgid(0, 0)`, Linux `PR_SET_PDEATHSIG(SIGKILL)` + parent-death watcher, `fcntl(F_SETFD, 0)` only for explicit auxiliary/CDP pipes (`fd 3/4`), and `0o600`/`0o700` permissions.
  Explicit Unix shutdown sends SIGTERM to the managed process group and gives it up to three seconds to exit before SIGKILL. A shorter caller deadline limits the grace period.
- Desktop static assets, preview isolation & CEF 135 OSR sandbox boundaries:
  - In-RAM `coop-code://app` web asset store ([`asset_protocol.rs`](core/bins/coop-desktop/src/asset_protocol.rs)): `InRamAssetStore::load_from_dir` skips `.map` source-map files by default (`InRamAssetStore::load_from_dir_with_options(root, true)` is required to opt in), and missing `.map` requests return `404` instead of SPA fallback. Production web builds use `COOP_CODE_WEB_SOURCEMAP=0` ([`vite.config.ts`](apps/web/vite.config.ts)) so release bundles omit `.map` files.
  - Guest WebView2 preview surfaces ([`webview2_surfaces.inc`](native-cpp/os-capture/src/webview2_surfaces.inc), [`webview2_surface_env.inc`](native-cpp/os-capture/src/webview2_surface_env.inc), [`host_port/surfaces.rs`](core/bins/coop-desktop/src/host_port/surfaces.rs)): separate per-profile environment with `put_IsWebMessageEnabled(FALSE)`, `put_AreHostObjectsAllowed(FALSE)`, and no `window.desktopBridge` script.
  - Optional CEF 135 sidecar ([`verify.rs`](core/crates/coop-preview-protocol/src/verify.rs), [`sidecar_host.rs`](core/bins/coop-desktop/src/sidecar_host.rs), [`main.cpp`](extensions/embedded-browser-cef/src/main.cpp), [`CMakeLists.txt`](extensions/embedded-browser-cef/CMakeLists.txt)): Ed25519 manifest `.sig` + SHA-256 verification (unsigned fallbacks ignored), `--remote-debugging-pipe` only (zero TCP debugging port, `command_line_args_disabled = true`), Windows control-child `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` + `PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY` (`DEP_ENABLE`, `HEAP_TERMINATE_ALWAYS_ON`, `BOTTOM_UP_ASLR_ALWAYS_ON`) + `BrowserJob`. **Platform sandbox boundary:** Linux runs with Chromium's OS sandbox enabled (`settings.no_sandbox = false`); Windows builds default to `COOP_CEF_WIN_SANDBOX=OFF` (`settings.no_sandbox = true`) unless built with MSVC `/MT` and `cef_sandbox.lib` (`-DCOOP_CEF_WIN_SANDBOX=ON`).

## Provider read-only enforcement & sandbox boundaries

`TurnAccess.read_only` ([`provider_execution/tools.rs`](core/crates/coop-server-runtime/src/provider_execution/tools.rs), set for `InteractionMode::Plan` or `coop:read-only`/`read-only` thread tags, failing closed on malformed tag entries) binds both the turn-scoped host MCP session and per-provider launch/protocol restrictions. `coop-server` does not wrap provider CLIs in a host OS container; enforcement relies on the MCP session boundary and the per-provider driver controls below:

- **Host MCP session boundary** ([`provider_execution/tools.rs`](core/crates/coop-server-runtime/src/provider_execution/tools.rs), [`session_registry.rs`](core/crates/coop-mcp/src/session_registry.rs), [`registry.rs`](core/crates/coop-mcp/src/registry.rs), [`catalog.rs`](core/crates/coop-mcp/src/catalog.rs), [`mcp_tools/access.rs`](core/crates/coop-server-gateway/src/mcp_tools/access.rs)): `McpSessionRequest.read_only` forces `McpProfileTier::ReadonlyLeaf`, strips `Preview`/`Device` capabilities and `prewarmed_groups`, stores only the SHA-256 token hash with a 30-minute liveness window, and revokes the session on `TurnTools` drop. `authorize_tool_call` restricts read-only sessions to the 4 `READONLY_LEAF_TOOLS` (`task_plan`, `send_to_user`, `coop_web_fetch`, `coop_expand_ref`) with `spec.readonly`, while `mcp_tools/access.rs` rejects `is_read_only_leaf()` callers on thread/environment write helpers.
- **Codex** ([`codex.rs`](core/crates/coop-server-runtime/src/provider_execution/codex.rs), [`codex_support.rs`](core/crates/coop-server-runtime/src/provider_execution/codex_support.rs), [`turns.rs`](core/crates/coop-provider-codex/src/turns.rs), [`approvals.rs`](core/crates/coop-provider-codex/src/approvals.rs)): passes `sandbox: "read-only"` (`sandboxPolicy.type = "readOnly"`), `approvalPolicy: "untrusted"`, `approvalsReviewer: "user"`, mounts a `ReadonlyLeaf` host MCP session, and hard-denies auto-approval on reverse requests.
- **Claude** ([`claude.rs`](core/crates/coop-server-runtime/src/provider_execution/claude.rs), [`claude/control.rs`](core/crates/coop-server-runtime/src/provider_execution/claude/control.rs), [`session.rs`](core/crates/coop-provider-claude/src/session.rs), [`control.rs`](core/crates/coop-provider-claude/src/control.rs)): launches with `--permission-mode plan` and `--tools Read,Skill,Glob,Grep,WebSearch,WebFetch`, mounts a `ReadonlyLeaf` host MCP session at startup, blocks subsequent `set_permission_mode`/`mcp_set_servers`, and denies all non-allowlisted `can_use_tool` / control approvals.
- **Muse** ([`native/muse.rs`](core/crates/coop-server-runtime/src/provider_execution/native/muse.rs), [`launch.rs`](core/crates/coop-provider-muse/src/launch.rs)): launches `muse serve --disable-shell --disable-write` (omitting `--trust-workspace` and `--disable-sandbox`), omits host MCP, and declines runtime approval prompts.
- **Pi** ([`native.rs`](core/crates/coop-server-runtime/src/provider_execution/native.rs), [`native/pi.rs`](core/crates/coop-server-runtime/src/provider_execution/native/pi.rs), [`pi_rpc.rs`](core/crates/coop-provider-rpc-http/src/pi_rpc.rs)): appends `--no-extensions --no-tools` (stripping user extension/tool-selection flags), omits host MCP, and cancels `confirm` UI requests.
- **OpenCode v1/v2** ([`native/opencode/v1.rs`](core/crates/coop-server-runtime/src/provider_execution/native/opencode/v1.rs), [`v2.rs`](core/crates/coop-server-runtime/src/provider_execution/native/opencode/v2.rs)): omits host MCP; v1 enforces verified `permission: [{"permission":"*","pattern":"*","action":"deny"}]`; v2 sets `effect: "ask"` and auto-replies `"reject"` to every `permission.asked`.
- **ACP family (Antigravity, Grok, Kiro, fx, ACP Registry)** ([`native/acp.rs`](core/crates/coop-server-runtime/src/provider_execution/native/acp.rs), [`native/env.rs`](core/crates/coop-server-runtime/src/provider_execution/native/env.rs), [`native/permission.rs`](core/crates/coop-server-runtime/src/provider_execution/native/permission.rs), [`policy.rs`](core/crates/coop-provider-acp/src/policy.rs)): omits host MCP, requires a provider-advertised restricted mode (`read-only`/`readonly`/`plan`, failing closed if absent), launches Grok with `--permission-mode default`, disables Kiro `autopilot`, and denies all non-`read|search|think` `session/request_permission` calls.
- **Cursor** ([`native/cursor.rs`](core/crates/coop-server-runtime/src/provider_execution/native/cursor.rs)): omits host MCP and runs `--print --output-format stream-json` without `--force` (relies on Cursor CLI non-forced defaults rather than a host OS sandbox).

## How to audit and triage

- Name the precondition first. If a chain starts with "the attacker holds a
  full-scope token", it is a new vulnerability only if it widens that token's
  reach (2–3), outlives revocation (5), or shows how the token leaks (6).
- Check the reported commit against `main`. Reports often trail fixes.
- Prove a finding with a failing test at the lowest layer that shows it, as
  [Verification Gates](AGENTS.md#verification-gates) describes. Do not run a PoC against
  `~/.coop-code` or any live environment. Pass an isolated `--home-dir` on seeded data.
- Treat report attachments as untrusted. Extract them into an empty directory
  outside the worktree and read PoCs before running anything.
- Fix confirmed findings rather than filing them. Keep advisory details out of
  public PRs until the fix ships.
- When a boundary here changes, update this file and the internal doc that
  explains it in the same PR.
