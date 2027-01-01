# Text generation models

Co-op Code writes some text for you: thread titles, commit messages, pull request titles and
descriptions, branch names, and voice transcript cleanup. Pick the model for this in
**Settings → Threads → Text generation model**. **Settings → Source control & issues** and
**Settings → Voice** can each pick a different one.

By default, a coding agent such as Codex or Claude writes this text, starting a session for each
request. A **text generator** — a model API that only writes text — is usually faster and cheaper.

## Add a text generator

Go to **Settings → Providers → Text generators** and choose **Add generator**:

- **Built-in service** — choose a provider such as DeepSeek, Google Gemini, OpenAI, Anthropic,
  or OpenRouter and enter a key for that API. Use the matching regional preset if the provider issues
  separate keys by region.
- **Custom (OpenAI-compatible)** — enter the base URL of any other endpoint, such as Ollama at
  `http://localhost:11434/v1` or LM Studio. Local endpoints usually need no key. The environment's
  server makes the requests, so on a remote environment `localhost` means that machine, not yours.

Give it a name if you add more than one from the same service. Your key is stored on the
environment, like other [secrets](./secrets.md), and can come from a secret provider instead of
being typed in.

Co-op Code lists the service's models to check the connection. Select **Done** once it connects,
or expand **Text generation models (optional)** to choose models for individual text tasks.
**Test** next to a picker has the chosen model answer a tiny prompt, which proves the key works.
Some services list their models without checking it. **Show models** in the generator's menu
lists its models and refreshes the list after the service adds some.

Each request sends the API what the task needs, such as the staged diff for a commit message.

Turning a generator off or removing it sends its work back to the environment's text generation
model.

## Delegate to an expert API

In **Settings → API delegation**, add a named delegation target backed by an enabled text generator.
The first target becomes the default. To use another target by default, choose **Set as default** in
the list. Set when Code should delegate and turn on automatic delegation. You can also ask Code to
use a specific target for a task. Once a target is configured, you can switch **API delegation** on or off in the chat model picker. The switch applies to all chats in the current environment.

**Outbound credential protection** defaults to redacting suspected credentials in source, tool results, and replies. Source line numbers are preserved. Choose **Block all credential matches** to stop the delegation on a match, or **Block only sensitive files and configured keys** to share ordinary code verbatim. **Allow sensitive attachments with approval** lets you send a specific sensitive file to the displayed model API. Approval applies to that attachment for the current turn. Reattach it to share it again. The model's own file reads still block sensitive files and configured keys.

Expand **Expert context preview** to see the scope and size of the context selected for a delegation. To approve that scope before sending, enable **Review context before sending** on the delegation target. Declining stops the delegation. Subsequent expert tool calls appear separately in its activity.

For public research, Code can provide the official links it wants checked. The tool reads the
publisher's pages first and returns source links, short supporting excerpts, and any outstanding
questions. Code can ask the same expert to look into those gaps without starting the research over.
Follow-ups reuse the original expert, task mode and permissions. A narrower follow-up can use approved source excerpts from the same session even if the earlier answer was cut short. If the result asks for source again, attach the relevant lines to the follow-up. If the session has expired, Code can start a new one for the remaining question. When an expert reaches its tool budget, it gets a final opportunity to summarize the evidence and identify gaps.

For longer tasks, Code can delegate in the background while it works on another part of your request. During the same turn it can check the current phase, the last observed activity, and the remaining tool-output budget, then collect the result. The initial task, attached text and evidence share a character budget with later tool results. Images have separate size and count limits. Collect finished results promptly to free capacity. Each uncollected result keeps its slot for up to 20 minutes.

If an expert returns a short answer in the wrong format, Code can ask the same expert to reformat that draft once. This extra API call has no tools and its result goes through the usual evidence checks.

Allow workspace context on an expert profile only if you want its API to receive the files, diffs,
images, or conversation excerpts that Code references. You can also allow that expert to propose
exact edits to existing files. Each edit waits for your approval in the Code conversation.

## What text generators can't do

Review guides read the checkout over many steps, so they always use a coding agent. If your source
control writer model is a text generator, review guides use Codex or Claude instead, and fail if
neither is set up. To choose which, pick one in **Settings → Source control & issues → Review guide model**.

A [managed policy](./managed-policy.md) that limits providers also turns off text generators.
