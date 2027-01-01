# Outside agents

Agents that Co-op Code did not start can work with an environment through its MCP
server. They can read projects and threads, start and message threads, and
check which providers and models are available. This covers Claude Code or
Codex in your own terminal, ChatGPT, and bots that support MCP. Each agent signs
in once, and you choose what it may do.

## Connect a local MCP client

Use the local server address followed by `/mcp`, for example `http://127.0.0.1:3773/mcp`. When the client opens the approval page, check the client name, callback and requested access. A browser signed in to the local environment with permission to manage access can approve the request.

- **Read only** lets the agent read projects and threads and see
  the available providers and models. It cannot change anything.
- **Supervised** through **Full access** also let it start, message and stop
  threads in every project. A thread it starts or steers cannot run with more
  permissions than the mode you chose.

## What outside agents can call

Some tools only work for an agent running inside a Co-op Code thread, because they act
as that thread: subagents, secret requests, rendered HTML, the browser preview,
devices, and worktree handoff. They still appear in an outside agent's tool
list, but calling one returns an error saying it needs an agent running inside
Co-op Code.

- To hand off work, start a thread with `coop_thread_launch`, then follow it with
  `coop_thread_wait` or `coop_thread_read`, instead of `create_threads` or
  `delegate_task`.
- Tools that default to the caller's own project or thread need an explicit
  `projectId` or `threadId`.
- To list threads across projects, call `coop_thread_list` with
  `allProjects: true`, or use `coop_thread_search`.

## Claude Code

```sh
claude mcp add --transport http coop-code https://<environment-address>/mcp
claude mcp login coop-code
```

`claude mcp login` opens the sign-in page in your browser. On a machine
without a browser, add `--no-browser`, open the printed URL elsewhere, and
paste the final URL back when asked. `claude mcp list` shows `coop-code` as connected
once you approve.

## Codex

```sh
codex mcp add coop-code --url https://<environment-address>/mcp
codex mcp login coop-code
```

`codex mcp login --no-browser` prints the sign-in URL instead of opening it.
`codex mcp list` shows `coop-code` with OAuth once you approve.

## Other agents and bots

Any agent that supports remote MCP servers over HTTP with OAuth can connect. Give
it the MCP URL and choose OAuth, and the agent finds the sign-in settings itself.
Agents without OAuth support cannot connect.

## Scripts on the host

On the machine that runs the environment, `coop-code thread` uses the same tools
without a sign-in:

```sh
id=$(coop-code thread start . "Find why the tests are slow")
coop-code thread send "$id" "Now fix it" --wait
coop-code thread show "$id"
coop-code thread list
```

`.` means the project that contains the current folder, or a git worktree of
its repository; a project id also works. A new thread uses the project's
default model and permission mode, and runs in the project folder unless you
pass `--worktree <base-branch>`. `send` never interrupts: a busy thread gets
the message as its next turn. Pass `-` as the message to read it from stdin.

To choose the model, pass `--provider <instance-id> --model <slug>`. Add
`--option id=value` for each model option, such as `--option effort=high`.
Option ids and values depend on the model; `true` and `false` set on/off
options.

`--wait` prints the agent's reply. It exits 1 when the run fails or stops, and
2 when the agent waits for an answer you give in the app. Add `--json` for a
result that always includes the thread id.

A sign-in lasts 30 days. Approve a new sign-in when the agent reconnects after it expires.
