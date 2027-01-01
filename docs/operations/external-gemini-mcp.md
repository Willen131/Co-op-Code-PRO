# 在 Gemini 中连接 Co-op Code 外部 MCP

服务端在 `127.0.0.1:3774/mcp` 提供 **13 个仅外部 MCP 工具**（不向内置代理/桌面内部 MCP 暴露；`tools/list < 11.5 KiB`，单次响应 `<= 31 KiB`，只读工具均标注 `readOnlyHint`）。除原有的 8 个工作区与派单观测工具外，新增 5 个免本地模型直驱与线程交互工具。公网仅转发该回环监听器（`8443` 或 `10000`），保留手机访问使用的 `443 → 127.0.0.1:3773` 为 tailnet 内网服务。Funnel 会将发现与授权端点暴露到公网，请先限制工作区范围并保护凭据。

## 优先方式：在桌面端设置中一键配置与配对

桌面版推荐直接通过 **设置 → Gemini 桌面端连接**（Settings → Gemini desktop connection）（`/settings/gemini-desktop`）完成配置与配对，无需手动执行 CLI 或 `tailscale funnel` 命令：

1. **检查状态并一键配置**：页面实时展示五项状态检查——`listener`（本地回环监听）、`tailscale`（在线与 MagicDNS）、`funnel`（`8443`/`10000` 路由归属）、`https`（OAuth 资源元数据自检）和 `workspace`（已开放工作区）。先确认 [Tailscale Funnel 前置条件](https://tailscale.com/docs/features/tailscale-funnel) 已开启，再点击一键配置（Auto-configure）：后端自动启动 `127.0.0.1:3774` 监听并配置所选端口（默认 `8443`，可选 `10000`）的 Funnel 转发，不改动手机访问的 `443` 端口；配置持久化在 `<home>/userdata/external-mcp-access.json`。退出应用时，若开启自动关闭（`autoCloseFunnel`），后端仅在复核路由归属为本机监听器后卸载自有 Funnel 路由。
2. **收窄工作区访问范围**：默认仅开放已注册项目（`projects`）；如需限制注册新项目时可选的本地目录，可切换至白名单文件夹模式（`folders`）并增删目录。系统目录、敏感凭据目录以及符号链接/重解析点始终被拒绝。
3. **按权限档位一键配对**：选择所需访问级别，推荐 **Supervised**（`approval-required`）或 **Read only**（`read-only`），亦支持 `auto-accept-edits`、`auto`、`full-access`。生成一次性配对码，复制公网 MCP 地址与配对码。授权后可在相应客户端旁点击 **撤销授权**（Revoke），吊销该条授权并停止它的直驱会话和命令。其他客户端和未兑换的配对码仍然有效。要一次性清除全部授权，请选择 **吊销全部外部授权**（Revoke all access）。
4. **查看脱敏调用日志**：页面保留最近 10 条工具调用诊断（工具名、结果状态、耗时、响应字节、是否截断，以及单独出现的 `list`、`search`、`read` 或经校验的 `thread_<24hex>` ID），不记录明文路径、命令、代码、计划步骤、搜索词或提示词，支持随时刷新或清空。

**仅在本机使用**时，开启本地 MCP 监听器并确保至少有一个工作区可用即可，无需一键配置或启用 Funnel。页面显示“本机 MCP 已就绪”时，可使用 `http://127.0.0.1:3774/mcp`。此状态只描述本机访问。Funnel 开关（`funnelEnabled`）表示应用是否管理该路由，`checks.funnel` 反映最近一次路由检测结果。`unchecked` 表示尚未确认，不能据此判断公网是否开放。用 **重新检测**（Check again）更新检测结果。

首次配置时会导入有效的 `COOP_EXTERNAL_MCP_ROOTS` 目录。保存后以界面中的目录和模式为准。移除目录会禁止从该目录注册新项目。已注册的项目在两种模式下均可访问。请勿将整个盘符注册为项目。

从旧版升级后，尚未登记在授权记录中的外部 OAuth 客户端需重新配对。配对码有效期为 10 分钟。吊销全部外部授权会清除外部 OAuth 授权、未兑换的桌面配对码和待交换的授权码，并停用当前静态令牌。需要恢复静态接入时，请更换令牌后重启。吊销全部授权或关闭监听器也会停止直驱会话和命令，并清除待处理的直驱审批。通过 `coop_dispatch_task` 启动的本地代理任务需要单独停止。客户端列表显示本版本签发且尚未过期的 OAuth 授权，不代表客户端此刻在线。

## 在 Gemini 网页版中绑定

1. 按 [Google 的账号和地区要求](https://support.google.com/gemini/answer/17209137) 登录 [Gemini 网页版](https://gemini.google.com/)，打开 **Settings → Connected Apps → Custom apps → Add a custom app**（部分界面需先打开 Personal Intelligence）。Google 指南目前要求美国地区、年满 18 岁、个人账号、英文界面并开启 History。
2. 粘贴桌面设置页生成的公网地址 `https://<节点>.<网络>.ts.net:8443/mcp`（如选 `10000` 则替换端口）。服务支持动态客户端注册与 PKCE S256；按提示进入 **Connect an agent** 授权页，核对客户端名称与回调地址，选择与配对码匹配的权限档位（建议 Supervised），输入配对码确认。桌面端生成的随机配对码不带档位前缀，服务端按签发时记录的档位校验。
3. 连接后建议按顺序使用：`coop_list_capabilities` 查看可用提供方与项目 → `coop_select_workspace` 选择项目（只读授权仅可选已有项目，注册新项目需操作权限）→ `coop_read_workspace` 列目录、搜索、按行读取，或以 `mode: "batch"` 传入顶层 `projectId` 与 1 至 8 项 `requests` 批量读取并返回 `results`。
4. 通过 `coop_dispatch_task` 单次派单或传入 1 至 8 项 `tasks` 数组并发派单返回 `results`，保存 `threadId`（默认 `root` + `approval-required`，工作树隔离传 `worktree`；受限 MCP 工作树不会自动执行仓库初始化脚本）。通过 `coop_watch_thread` 传入单个 `threadId` 或 1 至 8 项 `threadIds`（返回 `threads`）及 `afterSequence` 追踪进度，单多查询均附带 `plan: { completed, total, steps }` 与含 `driver`/`model` 的 `subagents`；代理线程审批与提问可在桌面端或经 `coop_resolve_prompt` 处理；支持 `coop_send_followup` 追加指令、`coop_stop_thread` 中止及 `coop_thread_diff` 分页查看检查点差异。

## 在 Gemini 桌面端直接工作

外部监听器提供 13 个工具。使用直驱时，Gemini 负责规划和执行，Co-op Code 负责显示消息、进度、计划、命令输出和文件差异。无需选择本地模型。仅 `coop_list_capabilities`、`coop_read_workspace`、`coop_watch_thread`、`coop_thread_diff` 和 `coop_read_thread` 标记为只读。`coop_select_workspace` 可以注册项目，因此不标为只读。

1. 调用 `coop_direct_session`，传入 `action: "start"`、标题 `title`、任务 `prompt` 以及 `projectId` 或 `workspacePath`，可选附带 `plan: [{ step, status: "pending"|"in_progress"|"completed", subtitle? }]` 同步原生任务计划。保存返回的 `threadId`。默认在项目根目录工作，使用 `isolation: "worktree"` 可从 Git HEAD 创建独立工作树。直驱不运行仓库初始化脚本。草稿项目只能使用 `root`。
2. 用 `action: "progress"` 和 `message`（可选更新 `plan`）汇报进度。收到 `stopped: true` 后停止操作。`coop_direct_edit` 和 `coop_direct_exec` 返回的 `pendingUserMessages` 是尚未读取的桌面用户消息数。若大于零，在继续操作前调用 `progress`，读取 `userMessages` 并据此调整计划。若 `nextAfterSequence` 非空，将其作为下一次 `progress` 的 `afterSequence` 续读。收到未读提示时，当前编辑或命令可能已经执行，请勿重复提交。
3. 使用 `coop_direct_edit` 提交 1 至 20 项 `operations`。每项传入 `op` 和相对路径 `path`。写入用 `write` 和 `content`，替换用 `patch` 和 `oldText`、`newText`，多处替换可设 `replaceAll: true`。移动用 `move` 和 `to`，删除单文件用 `delete`。可选开启 `autoCheckpoint: true` 自动捕获检查点返回 `checkpointId`，或附带 `verify: { command, args?, cwd?, waitMs? }` 在应用后运行校验并返回 `verify` 结果。每个文件最多写入 2 MiB。路径不得穿越工作区、经过链接或指向受保护文件。
4. 调用 `coop_direct_exec`，传入 `mode: "run"` 和命令字符串 `command`。大输出会自动折叠使 `stdout + stderr <= 6 KiB` 并返回 `dietRef`，可用 `mode: "expand"` 传入 `dietRef` 及 `grep`/`startLine`/`endLine` 或 `offset`/`maxBytes` 按需展开返回 `text`。收到 `running` 后用相同的 `commandId` 和 `mode: "poll"` 续读输出，或用 `mode: "kill"` 终止进程树。
5. Git 项目可用 `action: "checkpoint"` 保存检查点。用 `action: "rollback"` 和本会话的 `checkpointId` 恢复工作区。恢复会停止直驱命令，可能覆盖本地修改并删除未跟踪文件。直驱回滚先检查所有受影响路径。涉及受保护文件、硬链接、符号链接，或 Git 无法生成安全的逐文件恢复列表时，整次回滚会被拒绝。建议多人同时修改时使用独立工作树。
6. 用 `action: "complete"` 或 `"fail"` 提交 Markdown 格式的 `summary`，结束运行并回收进程。Git 项目可随后通过 `coop_thread_diff` 查看整轮差异。

**继续已结束的直驱线程**时，用原授权调用 `coop_direct_session`，例如 `{"action":"resume","threadId":"<原线程 ID>","prompt":"继续检查测试结果"}`。上一轮须已完成、失败、取消或中断。新一轮沿用原 `threadId`、工作区、隔离方式和权限，返回新的 `runId`。不要重传启动参数，也不要用 `coop_send_followup` 重启已结束的直驱线程。

仅 Git 项目可使用 `autoCheckpoint`。返回的 `checkpointId` 对应这批操作写入前的工作区状态。在同一轮中用它回滚可撤销这批编辑，也会丢弃之后的修改。如果 `verify.status` 为 `approval_pending`，文件已经写入。桌面批准后，按 `verify.retryTool` 调用 `coop_direct_exec`，传入同一 `threadId`、`mode: "run"`、原验证参数和 `verify.requestId`。不要重复提交编辑。

在活动会话内使用 `dietRef` 展开输出。单份快照最多保留 4 MiB，超限时 `clamped` 为真，仅保留首尾，`stdoutBytes` 为 null。分页用 `nextOffset` 续读。检索历史会话时，`query` 至少两个字符，最多返回 50 条。

`coop_watch_thread` 用每个线程自己的事件序号判断 `changed`。批量响应的 `sequence` 是所选线程的最大事件序号。续读同一组线程时将它传给 `afterSequence`。

### 权限与审批

选择 `auto` 或 `full-access` 时，直驱可以免审批编辑文件和运行任意命令。命令继承当前系统用户的操作权限，可以访问工作区外的文件。只希望自动接受文件编辑时，请选择 `auto-accept-edits`。

`runtimeMode` 默认为 `approval-required`，最高权限由配对授权决定。文件编辑、回滚和命令执行遇到审批时，`waitMs` 默认 15 秒，最多 25 秒。收到 `approval_pending` 后，**直驱本地审批（`direct-approval:*`）只能由桌面端用户亲自批准**，外部客户端不能通过 `coop_resolve_prompt` 自批（即使持有更高权限上限亦返回 `403`）；桌面批准后再用原参数附加 `requestId` 重试，更改操作内容需要重新审批。

| 授权上限              | 编辑和回滚 | 执行命令 | `coop_resolve_prompt` 可代批范围（仅非直驱线程）     |
| --------------------- | ---------- | -------- | ---------------------------------------------------- |
| `read-only`           | 禁止       | 禁止     | 无                                                   |
| `approval-required`   | 桌面审批   | 桌面审批 | 无                                                   |
| `auto-accept-edits`   | 允许       | 桌面审批 | 文件修改（直驱本地审批除外，仍需桌面批准）           |
| `auto`、`full-access` | 允许       | 允许     | 配对权限范围内的代理请求（直驱本地审批仍需桌面批准） |

`coop_read_thread` 支持传入 `query` 搜索匹配线程并返回 `threads`，或按 `threadId`、`offset` 和 `limit` 分页读取消息、运行状态、错误、待处理请求、检查点、`plan`（`{ completed, total, steps }`）与含 `driver`/`model` 的 `subagents`。`coop_resolve_prompt` 使用 `threadId` 和 `requestId` 指定非直驱线程的待处理请求，回答问题传 `answers`，审批传 `decision`。工具列表响应小于 11.5 KiB，单次工具响应最多 31 KiB。

## 公网暴露风险与验证限制

- **公网暴露范围**：启用 Tailscale Funnel 后，`https://<节点>.<网络>.ts.net:<8443|10000>` 对整个公网可见，任何互联网客户端都能访问 `/.well-known/oauth-*` 发现端点与 `/connect-agent`、`/oauth/mcp/*` 授权端点。务必在开启前收窄项目/文件夹白名单，避免把密钥、服务数据目录或凭据文件放入可读目录，默认开启“退出时自动关闭 Funnel”，并在不再使用时关闭转发或撤销授权。
- **本机自检不代表公网可达**：设置页的 `https` 检查从本机发起（禁用代理、不跟随重定向），仅验证本机回环监听器与 Funnel 路由返回了匹配主机名与端口的受保护资源元数据，**不能证明** Google 服务器或外部公网一定可连通。Tailscale ACL/Funnel 策略、节点权限、公司防火墙或 TLS/DNS 传播延迟仍可能导致 Gemini 侧连接失败。
- **自动化验证边界**：仓库内的浏览器组件测试与网关集成测试均在离线回环或 mock 环境下执行，不会开启真实公网 Funnel、不触碰用户生产数据目录，也不访问真实 `gemini.google.com`。真实 Gemini 账号绑定与公网连通性需由用户在满足 Google 条件后手动验收。
- **权限与协议边界**：工作区白名单和 `COOP_EXTERNAL_MCP_ROOTS` 仅限制 MCP 项目选择与文件读写范围，不能替代运行时沙箱；`coop_direct_exec` 仅设置命令工作目录，**不是 OS 沙盒**，进程仍具有当前操作系统用户权限。浏览器网页跨域直连 `/mcp` 会因 Origin 校验返回 `403`；未认证的 `/mcp` 请求返回 `401` 与 `WWW-Authenticate` 资源元数据地址。Google 接入指南未说明支持静态 Bearer，请优先使用 OAuth。

## 备选方式：无头服务端与 CLI 手动配置

无头模式下，未配置白名单时仅允许访问已注册项目。在无桌面界面（如独立 `coop-server`）或需要脚本化启动时，可回退到 CLI 手动配置。先在仓库根目录构建 `cargo build -p coop-server`，并将示例路径替换为可信项目绝对路径（不要同时运行两个持有同一数据目录的服务）：

```powershell
$env:COOP_EXTERNAL_MCP_ROOTS = 'C:\path\to\your-project'
$serverHome = Join-Path (Get-Location) 'target\external-mcp-home'
.\target\debug\coop-server.exe pair --home-dir $serverHome --ttl-secs 600 --label Gemini
.\target\debug\coop-server.exe serve --home-dir $serverHome --external-mcp-port 3774
```

- `pair` 需要独占数据库：先停止使用同一数据目录的服务，取输出中的 `credential` 作为配对码后再启动服务（默认有效 180 秒，示例设为 600 秒）；勿分享完整输出或其中的网页登录链接。
- 桌面端首次启动不占用 `3774`。打开监听或一键配置后，服务才绑定该端口，并在下次启动时恢复已保存的开关状态。设置 `COOP_EXTERNAL_MCP_PORT=0` 可禁用自动监听。
- 独立服务须显式指定 `COOP_EXTERNAL_MCP_PORT` 或 `--external-mcp-port`。命令行参数优先，端口冲突时报错，传 `0` 请求系统分配端口。环境变量指定的端口发生冲突时主服务继续运行。
- `COOP_EXTERNAL_MCP_ROOTS` 在 Windows 用分号分隔、Unix 用冒号分隔。可选 `COOP_EXTERNAL_MCP_TOKEN` 仅用于支持自定义请求头的非 OAuth 客户端，需至少 32 字节随机高熵令牌，默认权限上限 `approval-required`，勿放入 URL、命令行参数或仓库。
- 手动转发与停用 8443（保留 443 为 tailnet only，详见 [Funnel CLI](https://tailscale.com/docs/reference/tailscale-cli/funnel)）：

```powershell
tailscale serve status
tailscale funnel --bg --https=8443 http://127.0.0.1:3774
tailscale funnel status
# 停用时仅关闭对应端口，避免重置其他路由：
tailscale funnel --https=8443 off
```
