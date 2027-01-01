# Install Co-op Code

Follow the [local build and launch instructions](../../README.md#从源码构建与直接运行run-from-source). Use the same data directory each time you start the application.

## Windows desktop

Run the x64 installer and choose your language and installation directory. Closing the window keeps Co-op Code running in the system tray. Click the tray icon to return to the app, or use its menu to quit. To quit when closing the window, turn off **Settings → General → Close to system tray**.

The uninstaller lets you choose its language independently. Keep the default **No** at the cleanup prompt to retain your settings for the next installation.

### Data directory and upgrading

After an upgrade, Co-op Code can keep using your existing data directory **in place**.
Keep that directory on disk. Changes to chats and settings go there, and SQLite may create
a backup beside the database before upgrading its schema.

The desktop and server check `%USERPROFILE%\.coop-code` and the following locations for
conversations, events, projects, provider instances and agent presets.

- Under both `%LOCALAPPDATA%` and `%APPDATA%`, they check `CoopCodeOffline`, `Co-op Code`,
  `Co-op Code (Beta)`, `Co-op Code (Nightly)` and `CoopCode`.
- They also check `%USERPROFILE%\.t3` and `%APPDATA%\t3code-v2`.

When several directories contain data, the app uses activity and history size to select one.
It never merges directories. A fresh install uses `%USERPROFILE%\.coop-code`, even if the
WebView2 browser has already created `%LOCALAPPDATA%\Co-op Code\EBWebView`.

When the app adopts an older directory, it saves the choice in
`%USERPROFILE%\.coop-code\home-pointer.json`. A missing target or an invalid pointer triggers
a new search. To keep using `%USERPROFILE%\.coop-code`, close the desktop and server and
save `{"mode":"isolated"}` in that file. Remove the file to enable automatic selection again.

For a temporary override, use `--home-dir <dir>` or set `COOP_CODE_HOME`. Both leave the
pointer unchanged and store WebView2 data in `<dir>\EBWebView`. Only the command-line
option selects a separate desktop keyring by default.

## The coop-code command

Run `coop-code --help` to see the available commands. In the desktop app, open Settings and search for `coop-code command` to add the launcher to your PATH. Open a new terminal after changing PATH.

A project can put its shared settings and scripts in `coop-code.json` at the repository root. To reuse an existing project configuration, rename the file to `coop-code.json`.

## Providers

Open **Settings → Providers** in the web or desktop app, select the environment,
and enable the provider you want. Installation, login, and configuration belong
to that environment's machine.

| Provider     | Install and authenticate                                                                                                                                  |
| ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Codex        | [Connect with ChatGPT](./providers-codex.md#connect-with-chatgpt), or install [Codex CLI](https://developers.openai.com/codex/cli) and run `codex login`. |
| Claude       | Install [Claude Code](https://claude.com/product/claude-code), then run `claude auth login`.                                                              |
| Cursor       | Install [Cursor CLI](https://cursor.com/cli), then run `agent login`.                                                                                     |
| Grok Build   | Install [Grok Build CLI](https://x.ai/cli), then run `grok login`.                                                                                        |
| Kiro         | Install [Kiro CLI](https://kiro.dev/docs/cli/), then run `kiro-cli login`.                                                                                |
| OpenCode     | Install [OpenCode](https://opencode.ai), then run `opencode auth login`.                                                                                  |
| Antigravity  | Install and sign in with Google from Co-op Code's provider settings.                                                                                      |
| Pi           | Install [Pi](./providers-pi.md#set-up-pi) with Node.js 22.19 or newer, then run `pi` and `/login`.                                                        |
| Muse Code    | Install [Muse Code](https://dev.meta.ai/docs/muse-code) on the server, run `muse login`, then enable it in Settings → Providers.                          |
| fx           | Install [fx](https://fx.sh) with `curl -fsSL https://fx.sh/setup.sh \| bash`, then run `fx login`.                                                        |
| ACP Registry | Add an agent from the official [ACP Registry](./providers-acp.md) or configure a local ACP command in **Settings → Providers → Add provider**.            |

Provider CLIs must be on the server's `PATH`. If Co-op Code cannot find one, set its
**Binary path** in provider settings, especially when using a version manager.
Cursor's executable is `cursor-agent`, although its login command is
`agent login`. Codex connected through ChatGPT and Antigravity can use their
managed runtimes without a `PATH` entry.

Co-op Code warns when a provider version has known compatibility problems with your
release. Check **Settings → Providers** on that environment for the recommended
version or range. When its package manager supports installing a specific version,
you can install the recommendation there. Otherwise use the provider's installer
on the environment's machine. An unlisted version is unverified.

To see available provider updates, turn on **Check for provider updates** under
**Settings → Providers → Advanced**. Checks are off by default. When a provider
CLI is behind its latest release, its provider card shows the
available version. **Update now** runs the installer that owns the CLI
(Homebrew, mise, or a global npm, pnpm, Yarn, Bun, Volta, or Vite+ install), or
the CLI's own update command when Co-op Code cannot tell. Claude, Codex, and
OpenCode installs Co-op Code cannot identify stay manual: update them through the
installer you used. Co-op Code runs `mise upgrade`
only for a tool your mise config requests as `latest` when the provider's binary
path is a mise shim or under the tool's `installs/<tool>/latest` link; update a
pinned version, or a path into one version's directory, through mise yourself.
Update a CLI installed with Nix through Nix.
Cursor and Antigravity update with Co-op Code. Homebrew and Chocolatey installs
compare against the version their package manager offers, which can trail the
npm release; update Claude installed with Chocolatey through Chocolatey.

The managed runtimes for Antigravity and for Codex connected through ChatGPT
first install the release Co-op Code tested. When Co-op Code finds a newer compatible
release, their setup in **Settings → Providers** offers an update.

Add another provider instance for a separate account or configuration. Each
instance can have its own environment variables, such as API keys or a custom
base URL. Mark secret values as sensitive; after saving, Co-op Code does not display
their original values.

For provider-specific setup and accounts, see [Codex](./providers-codex.md),
[Claude](./providers-claude.md), [Cursor](./cursor.md), [OpenCode](./providers-opencode.md),
[Antigravity](./providers-antigravity.md), [Kiro](./providers-kiro.md),
[Pi](./providers-pi.md), [Muse Code](./providers-muse.md), [fx](./providers-fx.md), and [ACP Registry](./providers-acp.md).

### Provider check timeouts

If a provider works in its CLI but Co-op Code reports a timeout while checking it,
allow more time in the Co-op Code server's environment. For example, give Codex and
Claude readiness checks 60 seconds:

```bash
COOP_CODE_CODEX_PROBE_TIMEOUT_MS=60000 COOP_CODE_CLAUDE_PROBE_TIMEOUT_MS=60000 coop-code serve
```

For a remote environment, set these on the machine running the Co-op Code server.
Keep them in your launcher or service configuration to retain them across
updates, then restart the server. For systemd, add
`Environment=COOP_CODE_CODEX_PROBE_TIMEOUT_MS=60000` under `[Service]` in a service
override, reload systemd, and restart the service. Provider instances can also
set their own overrides in Settings → Providers.

Each variable extends that provider's readiness-probe deadlines; a phase whose
default is already longer keeps its default. Providers with several phases can
take longer than one deadline in total. Values must be whole milliseconds no
greater than 2147483647; unset or invalid values keep the defaults.

| Provider            | Environment variable                      |
| ------------------- | ----------------------------------------- |
| Codex               | `COOP_CODE_CODEX_PROBE_TIMEOUT_MS`        |
| Claude              | `COOP_CODE_CLAUDE_PROBE_TIMEOUT_MS`       |
| Cursor              | `COOP_CODE_CURSOR_PROBE_TIMEOUT_MS`       |
| Antigravity         | `COOP_CODE_ANTIGRAVITY_PROBE_TIMEOUT_MS`  |
| Grok                | `COOP_CODE_GROK_PROBE_TIMEOUT_MS`         |
| Kiro                | `COOP_CODE_KIRO_PROBE_TIMEOUT_MS`         |
| fx                  | `COOP_CODE_FX_PROBE_TIMEOUT_MS`           |
| Pi                  | `COOP_CODE_PI_PROBE_TIMEOUT_MS`           |
| Muse Code           | `COOP_CODE_MUSE_PROBE_TIMEOUT_MS`         |
| OpenCode            | `COOP_CODE_OPENCODE_PROBE_TIMEOUT_MS`     |
| ACP Registry agents | `COOP_CODE_ACP_REGISTRY_PROBE_TIMEOUT_MS` |

Longer deadlines also take longer to report a stalled check. These overrides
cover readiness and discovery, including OpenCode server startup. Usage and
config enrichment retain their own shorter limits. Turn execution, package
installation, update checks, and shutdown limits keep their existing behavior.
