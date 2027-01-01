# Usage and limits

Open **Usage** from the sidebar or the command palette, or press `mod+u` on web and
desktop when the terminal is not focused. Customize `usage.open` in
**Settings → Keybindings**.

On mobile, choose **Usage** in the workspace navigation.

## Understand your usage

**Usage** combines Codex, Claude Code, Grok Build, OpenCode, Antigravity, Pi, and Muse Code history
from your connected environments. It shows token use, cache savings, model breakdowns, and estimated API-equivalent
cost, split by token type and by speed. These estimates are not your subscription bill.
**Premium** is what Fast and Ultrafast requests cost above standard rates. Cost that cannot be
split, such as a provider-reported cost for a model without public rates, shows as **Other**.
Select a model under **Breakdown** to see its trend, cache hit rate, and cost per million tokens.

Totals depend on the history available on each server. Grok turns without a saved completed-turn
record are missing from the totals.
Text generation (thread titles, commit messages, PR text, branch names and review guides) is not in
the totals for Codex or Claude Code 2.0.63 and newer, because those runs save no session history.

The server keeps scanned usage history for 92 days by default. Claude Code deletes its own
transcripts after 30 days, so for older Claude usage this history is the only record left. To keep
it longer, set `usageHistoryRetentionDays` in `<Co-op Code home>/userdata/settings.json` to a number of days
such as `365`, or to `"unlimited"`. Usage views still show at most 90 days. Lowering the value
prunes older history on the next refresh, and raising it again does not bring pruned history back.
While `settings.json` cannot be read, nothing is pruned.

OpenCode reads its SQLite database and older JSON history. Antigravity reads local conversation
databases, including Coop-managed profiles. Set `OPENCODE_DATA_DIR` or `ANTIGRAVITY_DATA_DIR` on the
server to read a different data directory; comma-separated paths read multiple directories.

Usage includes each configured account's history, including disabled accounts. Custom homes follow
the account's home setting or its `CODEX_HOME`, `CLAUDE_CONFIG_DIR`, or `GROK_HOME` environment
variable. Pi reads `~/.pi/agent/sessions`, or the `sessions` directory under
`PI_CODING_AGENT_DIR`. Set `PI_CODING_AGENT_SESSION_DIR` to read a different session directory.
To include sessions saved through `--session-dir` or Pi's `sessionDir` setting, set this environment
variable to the same directory. Pi includes recorded tool and summary costs under `Tools/summaries`.
Muse Code reads native session history, including child sessions, from its local data directory.
Environment settings, including `XDG_DATA_HOME`, apply. Models without
known prices still contribute tokens and appear as unpriced. Set custom prices to estimate their cost.
Use absolute paths or paths starting with `~/` in the account`s environment settings.
Codex, Claude Code, and Muse Code also support Windows profile and application data variables.
Codex and Claude Code support an explicit WSL home, such as
`\\wsl.localhost\Ubuntu\home\dev\.codex`, or a directory under `XDG_CONFIG_HOME` on Linux.
Accounts sharing a history directory count once.

The server saves its first hostname in `<Co-op Code home>/usage-host-id`, so a recreated container keeps
its usage identity when Co-op Code home is persisted. Set `COOP_CODE_HOST_ID` to choose the identity
explicitly.

When your app and server support different providers, usage totals may cover only the providers
your app understands. Update the app to include newly supported providers.

On web and desktop, use the environment dropdown to filter costs, tokens, and limits. All
environments are selected by default. The dropdown shows which environments are still scanning;
results appear as each one responds, and figures still updating are dimmed.

Refresh Usage to rescan local history and fetch the public LiteLLM price table for estimates. Each running
environment also checks for updated prices once every 24 hours. If the download fails, Usage
uses the last saved prices.

## Set custom model prices

On web or desktop, open the environment dropdown on **Cost** or **Tokens**, then choose **Model prices** to add,
edit, or reset a model's estimated price. **Apply to** starts with your current Usage filter;
choose all environments or select individual destinations. Enter the exact model ID and USD
rates per million input and output tokens. You can enter any model ID, including models
without public pricing. When a model on **Usage** has no known price, select it under
**Breakdown** and choose **Set price** to open this table with that model added.

Cache read and cache write rates are optional and use the input rate when blank. Enter `0` for
tokens that are free. Saved prices replace automatic pricing for all of that environment's
history and are shared with clients connected to it. When environments have different prices,
cells show **Mixed**. Edit rates directly in the table, then choose **Save changes** to apply all
edited rows. Untouched cells keep each environment's rate. Select one environment to inspect its
prices. **Reset to automatic** marks a model's override for removal when you save; you can undo
it before saving.

To count one model as another, such as a preview model under its released name, enter the target
model ID under **Map to**. The mapped model no longer appears on **Usage**: its tokens and cost
move to the target model and use the target's price. Clear **Map to** or reset the row to show
the model on its own again.

Each destination reports whether the change saved. Offline or unavailable environments are
marked **Not saved**. Reconnect them and choose **Retry failed saves** to finish the same change
without writing again to environments that already saved. Changes are not queued after you close
the dialog.

## Show only some models

To count only some models, or to leave some out, add `usageModelFilter` to the server's
`settings.json` in its `userdata` directory, such as `~/.coop-code/userdata/settings.json`:

```json
{
  "usageModelFilter": {
    "include": [{ "provider": "claude", "model": "orbit-1" }, { "model": "orbit-2" }],
    "exclude": [{ "model": "drift-9" }]
  }
}
```

`include` keeps only the listed models and `exclude` leaves the listed models out. `provider` is
one of `claude`, `codex`, `grok`, `opencode`, `antigravity`, `pi`, or `muse`; omit it
to match a model ID from any provider. Use the model ID that Usage shows without **Map to**, such
as a provider-prefixed ID for Pi. Filters apply before **Map to**, so a model you leave out is not
counted under its mapped name. Usage applies each environment's own filter. Remove the setting to
show every model again.

If the setting is invalid, Usage ignores it and shows every model, and the next save of any other
setting removes it from `settings.json`.

## Check API balances and costs

In **Settings → Subscription limits & advanced usage**, select an environment and choose
**Add usage provider** under **API usage**. Save a key for that provider, enable its switch, then use
**Refresh API usage** in **Usage → Quotas**. Choose the region that issued your key for Kimi or MiniMax.

| Provider                    | What Usage shows                             | Credential                                             |
| --------------------------- | -------------------------------------------- | ------------------------------------------------------ |
| DeepSeek, Kimi, MiniMax API | Account balance                              | The provider's API key                                 |
| OpenRouter                  | Remaining credits                            | Management key                                         |
| OpenAI, Anthropic           | Billed costs across the last seven UTC dates | Organization Admin API key with cost access            |
| xAI                         | Billed costs across the last seven UTC dates | Management API key with billing access and the team ID |
| Novita AI                   | Remaining prepaid balance in USD             | API key with balance access                            |
| Vercel AI Gateway           | Remaining credits for the team               | The team's AI Gateway API key                          |
| AI/ML API                   | Remaining account credits                    | AI/ML API key                                          |

Search the provider picker by name. It includes billing and console links for services such as
Gemini API, Qwen, Microsoft Foundry, Hugging Face Inference Providers, GitHub Models,
Volcengine Ark, Baidu Qianfan, and OpenCode Console. Use **Custom dashboard** to save another
provider's HTTPS console. Open these links from **Usage** or **Settings** to check the account.

## Track subscription limits

Subscription quota queries default to off. In **Settings → Subscription limits & advanced usage**,
choose **Add usage provider** under **Subscription limits**. Enable subscription queries, read the
provider's terms, and confirm the provider's switch.
Choose **Refresh limits** in **Usage → Quotas** to see the reported windows, remaining percentages, and
reset times. The cards identify the source and when the environment last checked it.

Codex can query the official CLI's App Server for limits. Using this source may start the CLI
for a short read. Local sources use what the runtime has already reported. Claude Code can provide
limits from ordinary conversations after you enable it. If a runtime, such as Antigravity, provides
no local windows, Usage reports that no data is available. For MiniMax, add the Token Plan for
your region and save the plan key. Usage reads the session and weekly limits reported by the
plan. OpenCode Go shows its five-hour, weekly, and monthly windows with a Go plan API key.
GLM Coding Plan uses a plan key for the selected Zhipu or Z.ai region and shows the token
and MCP allowances reported by its quota interface.

You can add dashboard links for plans such as Claude on the web, Kiro, Kimi Code, Cursor,
GitHub Copilot, and Qwen. The tools' official **/usage** or **/status** commands also show
limits when offered.

Scheduled queries are optional. Choose 15 or 30 minutes for periodic refreshes on the selected
environment. A failed source reports its error. **Clear credentials and cache** turns off account
queries and clears the monitoring keys and results saved by this feature.

The provider and snapshot design was inspired by [CodexBar](https://github.com/steipete/CodexBar),
copyright © 2026 Peter Steinberger, [MIT](https://github.com/steipete/CodexBar/blob/main/LICENSE).

## Keyboard shortcuts

On web and desktop, open Usage from the command palette. While on Usage,
press `C` or `T` for Cost or Tokens while not typing in a field.
Use `Ctrl+Shift+1/2/3/4` (`Cmd+Shift+1/2/3/4` on macOS) for the past
24 hours, 7 days, 30 days, or 90 days.
Press `Escape` to return to the previous page. Customize these shortcuts in
**Settings → Keybindings**.
