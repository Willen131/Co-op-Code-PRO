# Development

## First checkout

Co-op Code uses [Vite+](https://viteplus.dev/guide/). Install its global `vp` command:

```sh
curl -fsSL https://vite.plus | bash
```

On Windows, in PowerShell:

```powershell
irm https://vite.plus/ps1 | iex
```

`vp` provides the Node version pinned in `package.json` (Node 26), so no separate Node install is
needed. From the repository root:

```sh
vp i
vp run dev
```

Open the pairing URL printed by the dev runner. The bare origin does not authenticate
a new browser.

Prefer a container? See [Dev container](../internals/devcontainer.md) for VS Code and Codespaces setup.

## Choosing a dev process

Use `vp run dev` to run the Rust server (3773) and Vite (5733) together.
`dev:server` and `dev:web` start them separately. `vp run dev:desktop` builds the web assets
and server, then starts the native `coop-desktop` host with those assets.

Flags go directly after the task name, for example `vp run dev --home-dir /tmp/coop-code-dev`.
Add `--browser` to open a browser automatically.

To stop a worktree's dev stack when its thread settles, import the **Dev** action from
`coop-code.json` in Settings > Projects > Actions and start it through the action menu or its
keybinding. Its `stopOnSettle` option lets Co-op Code stop the terminal and its child processes.
Running `vp run dev` through an agent's own shell tool does not attach it to this lifecycle.

### State and ports

Linked worktrees default to their own `.coop-code/userdata`, even when `COOP_CODE_HOME` is set.
Any other checkout, including the main checkout and every plain `git clone`, uses
`COOP_CODE_HOME` when it is set and otherwise `~/.coop-code/dev`, with default ports. Checkouts on
`~/.coop-code/dev` share one database, settings, and secrets, and only one of their servers can run
at a time. An explicit `--home-dir` wins in both cases. It and `COOP_CODE_HOME` store state in
`<home>/userdata`.
A home of `~/.coop-code`, from either source, still selects `~/.coop-code/dev`, because `~/.coop-code/userdata` is
the live install.
The launcher passes the resolved home directly to the native server. A new home starts empty.
Never run a development server against the live `~/.coop-code/userdata`.
Use an isolated test home as described in the [safety guidelines](../../AGENTS.md#hard-safety-redlines).

Pairing lockout state for the independent `local` and `funnel` trust zones (10 failed checks lock a
zone for 60 seconds) is stored in `<home>/userdata/pairing-rate-state.json`, which records only
SHA-256 digests of active credential IDs, failure counts, and lock expiry timestamps—never raw
credentials or sensitive request headers. The SQLite writer offloads a passive WAL checkpoint once
idle after 16 MiB of accumulated writes, and manual storage cleanup (`server.runStorageCleanup`)
also sweeps eligible deleted/orphan `coop-checkpoint-indexes` files alongside worktree, browser
artifact, and log retention.

Read ports from the `[dev-runner]` output. Worktrees derive stable preferences from their paths,
but occupied ports can shift them. `COOP_CODE_PORT_OFFSET` or `COOP_CODE_DEV_INSTANCE` can select a
different preference when needed.

#### Native binary default home resolution (Windows)

Both binaries use [home_resolution](../../core/crates/coop-sqlite/src/home_resolution.rs).
An explicit `--home-dir` (also `--base-dir` on the server) takes precedence over
`COOP_CODE_HOME`. Either bypasses pointer lookup and automatic adoption. Only an explicit
desktop CLI home sets `explicit_home`. WebView2 also honors the environment override.

Without an override, `resolve_default_home_dir_from` checks the pointer under
`%USERPROFILE%\.coop-code` (using `HOME` if needed), then compares the
[upgrade candidates](../user/install.md#data-directory-and-upgrading). An isolated pointer
selects the default. A redirected pointer needs an existing absolute directory with no
parent traversal or linked ancestors. Empty databases, lock files and WebView2 state alone
carry no weight. As in the kernel, an existing `statev2.sqlite` takes precedence over
`state.sqlite` in the same directory. Among comparable histories the latest event wins. If events are missing,
the resolver uses modification times of populated files. Asset counts break ties.

Only `prepare_default_home_from` persists an adopted directory. Under `home-pointer.lock`
it rechecks the existing pointer, syncs a unique sibling file and renames it to
`home-pointer.json`. A write failure logs a warning and leaves the selected directory usable.
LevelDB preferences are read in place. Older migrated profiles can still supply cached
preferences and provider data.

### Replay provider

The development server registers a local ACP agent, `Replay (dev)`. Its `showcase` model streams a short synthetic response through the adapter and UI. It uses no recorded conversations or paid provider. Bundled servers omit this development agent.

### Profiling dev startup

Run `vp run profile:startup` to capture the first 20 seconds of inherited Node processes under
`.coop-code/startup-profiles/<timestamp>`. Workers that execute the preload get separate profiles.
It starts the normal dev runner and accepts its flags.
Stop it with Ctrl+C after the capture. Set `COOP_CODE_STARTUP_PROFILE_DIR` to choose another output
directory. Profiling adds overhead, so compare readiness with an ordinary `vp run dev` run.

Open a `.cpuprofile` in Chrome DevTools' Performance panel for sampled function stacks and source
lines. Each `.modules.json` is a Chrome trace containing timed module resolution, loading,
synchronous subprocess calls, and startup measures. Per-file records include importer URLs,
source loading, preparation, recursive dependency linking, and top-level evaluation. Preparation
uses synchronous loader boundaries; linking includes dependencies, and CommonJS evaluation can
include nested `require` calls. Some ESM/CommonJS interop reports a combined stage. `.process.json` records the process, Node version, and capture window.
The server's nested Effect and SQL spans remain in `.coop-code/userdata/logs/server.trace.ndjson`.

The preload temporarily adds module-body timing markers and uses one automatic debugger pause
to instrument the live Node loader. The launcher adds `--no-node-snapshot` to inherited
`NODE_OPTIONS` because Node 26's snapshotted loader cannot accept that breakpoint. Include the
same flag when using the preload directly. This disables Node's built-in startup snapshot,
can change compilation-cache hits, and adds overhead.
Treat per-file captures as diagnostic runs; use uninstrumented runs for baseline startup latency.
The first entry module can compile before loader instrumentation is installed.

A fresh process still uses filesystem, Node compilation, provider, and Vite dependency caches.
Measure a missing Vite dependency cache separately from a restart with an existing database.
Neither the Vite ready message nor the HTTP listener proves that a browser has rendered the app.

### Sharing and remote debugging

`vp run dev --share` publishes the web port over the machine's tailnet and prints a pairing URL
for that origin. Give the tester the complete URL, including its token. The dev runner removes
its mapping on exit.

Leave `VITE_HTTP_URL` and `VITE_WS_URL` unset. Vite proxies the backend through the browser's
origin so the same build works over localhost and remote connections.

Shared runs enable bundled dev to avoid a network round trip for each import level.
`COOP_CODE_BUNDLED_DEV=0` opts out when debugging bundler differences. These traps matter
when changing this setup:

- The web entry must dynamically import the app so React refresh initializes before application
  chunks. Static imports can work on first load and fail after a route split.
- Bundled dev rebuilds Tailwind through watched files. Its ordinary Vite hot-update hook expects
  a server/module graph that Rolldown does not provide.
- The app and its routes are lazy chunks, built on first request. A plugin pre-bundles the
  startup chain when the server starts. Renaming or moving a startup route or the app entry
  silently drops it from that list.
- Bundled dev and `--built` hand Rolldown its own watcher, which skips Vite's default
  `node_modules` ignore. Those files are pnpm-store hardlinks, so another worktree's install or
  removal rebuilds every long-running server and leaks memory. Keep `node_modules` excluded.

The workarounds live in the [web entry](../../apps/web/src/bootstrap.ts),
[Tailwind plugin](../../apps/web/vite/tailwind.ts), and
[startup warmup](../../apps/web/vite/warmBundledDev.ts).

`vp run dev --share --built` skips the Vite dev server. It runs `vp build --watch` for the web
app, and the backend serves `apps/web/dist` on the same tailnet URL and pairing flow. Use it when
someone tests over a slow link or only needs to use the app: loads are production size, and the
first load does not wait for dev bundling. There is no HMR. After an edit, wait for the
`built in` line (about 6 s), then reload. Until the first build exists, the URL shows a page that
reloads by itself. The license manifest is not generated in this mode. `--built` requires
`--share` and the `dev` mode.

#### Reusable dev credential

Use this only on a hostname where you trust every service. Browsers send cookies to all ports
on that hostname. Any service you visit there can receive the reusable admin credential,
including services unrelated to Co-op Code. If you run untrusted services on that hostname, keep
normal per-environment pairing instead.

To use one browser profile across web dev worktrees on the same hostname, generate one fixed
value once:

```sh
openssl rand -hex 32
```

Put that value in the main checkout's gitignored `.env`:

```dotenv
COOP_CODE_DEV_AUTH_TOKEN=<the value generated above>
```

The `coop-code.json` Setup Worktree action links that file to each worktree's `.env`. The dev runner reads repository env files at startup. `.env.local` and inherited process
environment values override `.env`, so no per-worktree export is needed after setup. When syncing
dirty parent files into a child worktree through `coop-vcs`, gitignored files are skipped by default;
a parent checkout's local `coop-code.json` can opt specific ignored files in via `worktreeCopyFiles`
(up to 32 safe repo-relative paths, `<= 2 MiB` per file and `<= 32 MiB` total, rejecting symlinks,
multi-hardlink files, `.git`/`git~1`, and traversal).

For a manual worktree or launcher without that link, export the same fixed value instead:

```sh
export COOP_CODE_DEV_AUTH_TOKEN="<the value generated above>"
```

Do not generate a new value at startup. Start or restart `vp run dev --share` after configuration,
then open its printed startup pairing URL once per browser profile on that hostname. Later web dev
servers on the same hostname accept the shared cookie across ports. The cookie expires after 30
days. Reload an old tab if its URL now serves a replacement environment.

The token and startup pairing URLs are reusable administrative secrets. Never put them in a
commit, pull request, or public output. Every server still seeds its own auth database record at
startup and keeps its own SQLite data, signing key, and revocation state. Desktop and non-dev
servers ignore the value. See [environment authentication](../internals/environment-auth.md#reusable-dev-credential)
for the security model.

### Production web build and source maps

`apps/web/vite.config.ts` emits source maps by default for local debugging (`COOP_CODE_WEB_SOURCEMAP`
unset). For production web builds, set `COOP_CODE_WEB_SOURCEMAP=0` so release bundles ship without
`.map` files (use `COOP_CODE_WEB_SOURCEMAP=hidden` for hidden source maps):

```sh
COOP_CODE_WEB_SOURCEMAP=0 vp run --filter @coop-code/web build
```

In the desktop host (`core/bins/coop-desktop/src/asset_protocol.rs`), `InRamAssetStore::load_from_dir`
filters out `.map` files by default and serves `404` for missing `.map` requests instead of falling
back to `index.html`. Call `InRamAssetStore::load_from_dir_with_options(root, true)` to opt into
preloading `.map` files explicitly.

The Windows launcher uses the loopback gateway for the production bundle and keeps only a
minimal fallback shell in memory. Measure the directory loader separately when comparing
preload modes. Source map bytes on disk do not predict the launcher's working set.

## Checks

`vp run check:changed` runs CI's fast checks for your branch's changes: format and lint of the
changed files, `knip:check` when code or a manifest changes, the generated GraphQL checks, typecheck
of the affected packages and their dependents, and the test files beside the changed files. It also
runs the checks that read other files: the agent context budget when the server is affected, and
React Compiler coverage for only the changed web and mobile files. It maps
files to packages with [ci-changes.cjs](../../.github/scripts/ci-changes.cjs), as CI does. It
compares against the closest merge base with any remote's `main`, so a fork whose `main` lags
upstream still compares against upstream, or with a ref you pass. CI still runs the full
test suites and the jobs the summary lists, so a local pass does not promise a green CI run.

The steps run side by side, as many at once as the machine allows: one per two cores and per 6 GiB
of available memory. On a large machine a run takes about as long as its slowest step, usually
knip's exports pass at about 10 s. Pass `--concurrency <n>` or set `CHECK_CHANGED_CONCURRENCY` to
change the limit (`1` runs the steps one by one). A step that runs past `--timeout <seconds>` or
`CHECK_CHANGED_TIMEOUT` (default 900) is killed with every process it started and reported as
`TIMEOUT`, not as a failing check. When the files are exactly those of the last passing run, it prints that
run's summary instead of running again. Any change to a file, the install, or a generated file runs
the checks again.

While you iterate, run single checks:

```sh
vp test run <files>
vp lint <files>
vp run --filter <package> typecheck
```

In `apps/web`, a test that renders React or touches the DOM is named `*.browser.test.{ts,tsx}`
and runs in headless Chromium with the React Compiler on, like the app. There is no jsdom; other
`*.test.ts` files run in Node.

TypeScript workspaces typecheck with `effect-tsgo tsrs --noEmit` from `@effect/tsgo`: the
[tsrs](https://github.com/oxc-project/tsrs) checker with Effect diagnostics, quick fixes, and
refactors built in. VS Code's TypeScript 7
extension starts the same checker through `.vscode/tsdk/tsgo` (`js/ts.tsdk.path`), a POSIX
script, so on Windows open the workspace through WSL.

CI owns the full suite; see
[ci.yml](../../.github/workflows/ci.yml) for its current jobs.
On Windows, run the native installer checks with `python scripts/test-windows-upgrade.py` in an isolated test environment.

### Unused code

`vp run knip:check` checks unused files and dependencies across the repo and, at the same time,
unused runtime exports in `apps/web` and internal packages under `packages/` (see
[knip.jsonc](../../knip.jsonc)). CI enforces both checks.
Exported types and Effect schemas are allowed without consumers. The schema preprocessor
recognizes schema types, including aliases and schema classes; functions that create or decode
schemas remain checked. Canonical Effect service construction APIs stay exported with an explicit
`@public` annotation, which Knip recognizes. Completely unused files remain checked too.
Named exports in web UI component modules are kept as complete component sets. Knip ignores
unused exports in `apps/web/src/components/ui/*.tsx`, while still reporting an entire unused file.
Use `vp run knip --workspace apps/web` to audit one workspace, including exports,
or `vp run knip:production --workspace apps/web` to find code kept alive only by tests.
The full export audit still has findings and is not a repo-wide CI gate. Extend the
export check's workspace selectors as more workspaces become clean. Review callers before
deleting code; production mode can also report development scripts and test fixtures.
Runtime-discovered entrypoints and dependency exceptions belong in [knip.jsonc](../../knip.jsonc).

## Native release artifacts

Release artifacts for `v0.2.0` are built from the Rust binaries (`coop-desktop`, `coop-server`),
C++20 static libraries (`native-cpp/`), and sourcemap-free web assets (`COOP_CODE_WEB_SOURCEMAP=0`),
then assembled with native NSIS and `cargo xtask`—Electron and `electron-builder` are retired.

- **Windows installer & portable archives**: install Rust (Edition 2024), CMake 3.24+, Ninja,
  MinGW-w64 GCC 14+ (or MSVC 2022), Python 3.11+, and NSIS (`makensis.exe` with the x86-unicode
  `WinShell.dll` plugin). Build `apps/web/dist` and `cargo build --locked --release -p coop-server -p coop-desktop`,
  then run `python scripts/build-release-v0.2.0.py --assemble` to write
  `Co-op-Code-0.2.0-windows-x64-setup.exe`, portable `.zip`/`.tar.xz`, `SHA256SUMS.txt`, and
  `release-manifest-v0.2.0.json` under `dist/release-v0.2.0/`.
- **Installer sandbox checks**: run `python scripts/build-release-v0.2.0.py --verify-sandbox` or
  `python scripts/test-windows-upgrade.py` in an isolated test environment, and verify metadata
  and hashes with `cargo xtask package --artifacts`.
- **Linux headless server & CEF sidecar**: package the static `x86_64-musl` server with
  `cargo xtask release linux` and the optional signed Chromium 135 sidecar with
  `cargo xtask cef package`.

See the [release runbook](./release.md#windows) for full commands and signing notes.
