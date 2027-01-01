# 参与 Co-op Code

欢迎日常使用 Co-op Code 的用户报告和修复可复现的问题。提交前请先搜索已有 Issue 和 PR。如果有人正在处理同一问题，最有帮助的是说明你使用的版本、复现条件和验证结果。[项目 Issues](https://github.com/Willen131/Co-op-Code/issues)

## 报告问题

先在最新发布版复现。请写清版本号或提交号、操作系统、使用的是 Web 还是 Windows 桌面端，以及最短操作步骤、预期结果和实际结果。涉及智能体时请注明 provider。报告托盘问题时，请说明关闭窗口后的现象和「关闭窗口时最小化到系统托盘」的设置。报告 API 委派问题时，请注明使用的保护档位，以及从模型选择弹窗还是设置页操作。安全问题请走私下报告渠道。[Bug 报告表单](https://github.com/Willen131/Co-op-Code/issues/new?template=bug_report.yml) · [安全报告说明](.github/SECURITY.md)

<a id="prior-approval"></a>

## 哪些改动适合提交

外部 PR 主要接受 Bug 修复，包括崩溃、回归和可验证的性能问题。明显的小问题可以直接修复，较大的修复请关联 Issue。新增功能、界面改版、新 provider、架构、版本控制、认证方式或平台支持等提案，请先与维护者讨论。维护者邀请你实现时，请在 PR 中附上邀请链接。

<a id="one-problem"></a>

## 每个 PR 解决一个问题

把同一修复所需的客户端、服务端、协议、测试和文档改动放在一起。独立的清理或重构请单独提交。标题使用 Conventional Commits 格式，例如 `fix(desktop): restore the window from the system tray`。

<a id="verification"></a>

## 如何验证

按开发指南配置环境。在 PR 中写明如何触发问题、做了哪些检查，以及修复前后观察到的结果。推送前运行 `vp run check:changed`。Web 和桌面端共用的界面请在两个客户端验证。界面改动请把前后截图上传到 PR，涉及动画或时序时附短视频。[开发环境](docs/operations/development.md#first-checkout) · [仓库验证约定](AGENTS.md#verification-gates)

<a id="models"></a>

## 使用编程智能体

请在 PR 末尾注明生成代码所用的模型和运行工具。现有贡献规则接受 Gemini 4 Neon 和 Muse Wonder Full 生成的代码，同系列其他 Gemini 或 Muse Wonder 模型仅可用于评审。

<a id="open-pr-limit"></a>

## 评审与维护

每位贡献者最多同时保留三个开放 PR，超出的 PR 会被关闭。草稿也适用相同规则。发现重复报告、已修复的问题或已被替代的 PR 时，可以附上原始链接或已修复的版本号。

<a id="conflict-window"></a>

有合并冲突的 PR 会标记为 `needs-rebase`，七天内没有更新会被关闭。

<a id="closure-and-reconsideration"></a>

收到违反贡献规则的通知后，可在 72 小时内回复或更新提交以便复查。关闭后也可以说明修正内容，或提交专注于该问题的新 PR 并关联旧 PR。滥用自动化、反复催促或用其他账号规避限制可能导致封禁。
