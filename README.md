# Co-op Code PRO

<p align="left">
  <img src="assets/prod/coop-code-web-apple-touch-180.png" width="72" height="72" alt="Co-op Code PRO" />
</p>

[![CI](https://github.com/Willen131/Co-op-Code-PRO/actions/workflows/ci.yml/badge.svg)](https://github.com/Willen131/Co-op-Code-PRO/actions/workflows/ci.yml)
[![Release v0.2.0](https://img.shields.io/badge/release-v0.2.0-0f766e)](https://github.com/Willen131/Co-op-Code-PRO/releases/tag/v0.2.0)
[![Rust Edition 2024](https://img.shields.io/badge/Rust-Edition_2024-b45309)](#五层单向原生架构l0l4)
[![C++20 Static Engines](https://img.shields.io/badge/C%2B%2B-20_Static_SIMD-1d4ed8)](#五层单向原生架构l0l4)
[![License: MIT](https://img.shields.io/badge/License-MIT-374151)](LICENSE)

**Co-op Code PRO** 是一款**本地优先、零 Node.js 后端运行时、由纯 Rust（Edition 2024）与 C++20 静态原生引擎驱动**的高性能多智能体编程工作台。

你可以在同一套原生桌面界面或无头服务端中统一编排自己订阅的 **Codex、Claude Code、Cursor、Antigravity、OpenCode、Kiro、Grok、Pi、Muse Code、fx、ACP Registry（含 Gemini CLI 等）** 等 11 类编程智能体，实时审阅 Git Worktree 检查点差异、控制内嵌终端与零遮挡实时浏览器预览。所有会话与事件溯源状态均保存在本地 SQLite WAL 数据库，服务端默认仅监听 `127.0.0.1` 回环地址。

> **快速导航**: [核心性能实测对比](#核心性能与体积实测对比) · [五层单向原生架构](#五层单向原生架构l0l4) · [全量功能矩阵](#全量功能特性矩阵) · [下载与安装 v0.2.0](#快速下载与安装v020) · [可选 Chromium 135 扩展](#可选签名版-chromium-135-内置浏览器扩展) · [从源码构建](#从源码构建与直接运行run-from-source) · [English Overview](#english-overview)

---

## 核心性能与体积实测对比

`v0.2.0` 彻底移除了旧版捆绑的 Electron / Chromium 与 Node.js 运行时，改由原生双二进制（`coop-desktop` + `coop-server`）与系统共享 WebView2（及按需热插拔的签名 CEF 135 扩展）协同驱动：

| 指标             | v0.2.0 Windows x64 首轮基准实测                                                  |
| :--------------- | :------------------------------------------------------------------------------- |
| 原生程序         | 桌面端 8.94 MiB，服务端 25.05 MiB，合计 33.99 MiB                                |
| WebView2         | 2,110 个会话，未插桩，启动 150 秒后 6 个进程合计 189.20 MiB RSS / 105.39 MiB USS |
| 空闲通信         | 本地连接静置 30 秒，WebSocket 收发均为 0 B/s                                     |
| 设置与历史       | 遍历 26 个设置页，0 个长任务；切换历史会话 57–89 ms，保留滚动锚点                |
| OpenCode v2 压缩 | 停止后 35.7 ms 恢复输入；重试成功后上下文从 160,833 降至约 37,826 Tokens         |

以上为首轮基准测试的观测值，重新构建后的文件大小以发布页为准。压缩时可点击停止，只有成功完成才增加次数。上下文读数中的 `≈` 表示估算值，生成摘要的模型用量单独计入累计消耗。重新启动时，服务端会在接受连接前清理上次中断的运行和待执行任务。

---

## 五层单向原生架构（L0–L4）

全仓包含 **29 个工作区 crate（28 个 L0–L4 模块 crate + `core/xtask` 工具 crate）、3 个 C++20 静态原生库与 1 个独立签名 CEF OSR 扩展工程**，严格遵循自底向上的单向依赖有向无环图（由 `cargo xtask arch` 在每次 CI 提交时强制校验，完整模块台账见 [`CODEBASE_MAP.md`](CODEBASE_MAP.md)）：

```mermaid
flowchart TD
    L4["L4 可执行入口层: coop-server (纯无头单文件守护进程) · coop-desktop (Win32/WebView2 原生宿主)"]
    L3["L3 服务与引擎层: coop-server-gateway (Axum/WS/DPoP) · coop-server-runtime · coop-preview-engine · coop-extension-mgr"]
    L2["L2 编排与协议层: coop-orchestrator (纯函数状态机) · coop-context-diet · coop-sandbox · coop-mcp · coop-scm · coop-provider-*"]
    L1["L1 基础设施与 FFI 层: coop-sqlite (双通道 WAL) · coop-vcs · coop-pty · coop-process-guard · coop-ffi-speech · coop-ffi-desktop-os"]
    CPP["C++20 静态原生库 (零 RTTI / 零外部 DLL): speech-engine (whisper.cpp SIMD) · os-capture（media-recorder 独立未链接）"]
    L0["L0 纯契约与原语层: coop-primitives · coop-contracts (零 I/O / 零网络 / 零异步运行时)"]

    L4 --> L3 --> L2 --> L1 --> L0
    L1 --> CPP
```

- **无头服务端**：Linux `x86_64-musl` 服务端为 33,347,328 字节的静态 ELF，可单独部署到云服务器、容器或 WSL2。
- **录屏与独立原生模块**：生产录屏当前调用 `ffmpeg` CLI；`native-cpp/media-recorder` 为独立未链接的 C++20 静态模块（自带独立 CTest），不参与 Rust 二进制链接。
- **事件溯源一致性**：`coop-orchestrator` 以纯函数决议 77 类领域命令与 18 类 Outbox 副作用；`EventSink` 在单次 SQLite WAL 事务内原子提交领域事件、读模型投影、命令回执与 Outbox 队列。

---

## 全量功能特性矩阵

| 能力域                              | 原生实现细节                                                                                                                                                                                                                                                                                                                                      |
| :---------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **11 大原生 Agent 驱动**            | 原生适配 **Codex**（App-Server NDJSON）、**Claude Code**（双向 `stream-json` + Windows `>32KB` UTF-16 长参数文件转存）、**Cursor**（原生流 + `state.vscdb` 静默 OAuth 刷新）、**Antigravity / Kiro / Grok / fx / ACP Registry（含 Gemini CLI 等）**（ACP v1/v2 双协议族）、**OpenCode**、**Pi**、**Muse Code**，内置 429/402 配额自动回退调度器。 |
| **主从多级派单与无人值守**          | 支持 `delegate_task` 独立 Git Worktree 物理隔离并发派单、最多 4 跳 Relay 续接、`ReceiptGate` 交付物强校验及长周期 `/goal` 无人值守执行。                                                                                                                                                                                                          |
| **101 个内置 MCP 工具与三级网关**   | 按任务角色自动切换 `ReadonlyLeaf (4)`、`SmartTiered (12 核心 + 2 紧凑网关按需展开)` 与 `FullEager`，配合终端/大输出 `#ref` 折叠存储，节省 80%+ 上下文 Token。                                                                                                                                                                                     |
| **7 大代码托管平台 + Linear**       | 原生集成 **GitHub**（含 10% 交互请求配额预留）、**GitLab**、**Forgejo / Gitea**、**Bitbucket**、**Azure DevOps**、**GitCafe**、**Cursor Origin** 与 **Linear**，支持 PR 创建、CI 日志抓取与审查状态自动盯盘唤醒。                                                                                                                                 |
| **本地静态 `whisper.cpp` 语音引擎** | 静态内嵌 `whisper.cpp v1.8.2` + `ggml 0.9.4`，运行时自动分派 `AVX2` / `F16C` / `FMA` 指令集并提供通用 CPU 标量回退；支持 GGML 与 Q8_0 GGUF 模型，**空闲 5 分钟自动卸载权重并将 ~690 MB 私有内存归还系统**。                                                                                                                                       |
| **WSL2 / SSH 零 Node 静态推送**     | 桌面端无需远端预装 Node.js，通过 `--bootstrap-fd 0` 匿名标准输入注入一次性 HMAC 启动凭据，自动校验架构并一键推送、拉起静态 Linux `coop-server`。                                                                                                                                                                                                  |
| **Tailscale 与移动端安全协同**      | 内置 `Host` / `Origin` 严格守卫、**ES256 DPoP** 发送方约束令牌与一次性配对码；支持通过 Tailscale 连接手机端并以 256 KB 流式分块安全浏览与下载工作区大文件。                                                                                                                                                                                       |

---

## 快速下载与安装（`v0.2.0`）

前往 **[Co-op Code PRO v0.2.0 官方发布页](https://github.com/Willen131/Co-op-Code-PRO/releases/tag/v0.2.0)** 下载对应平台的安装包。安装包、便携包与 Linux 服务端均从同一标签构建。附件大小和 SHA-256 见发布页，也可按[构建指南](docs/operations/release.md)从源码构建。

| 发布产物                                           | 适用场景                                                       |
| :------------------------------------------------- | :------------------------------------------------------------- |
| **`Co-op-Code-0.2.0-windows-x64-setup.exe`**       | Windows 10/11 x64 安装程序，支持覆盖升级                       |
| **`Co-op-Code-0.2.0-windows-x64-portable.zip`**    | Windows 便携包，含桌面端、服务端和 Web 资源                    |
| **`Co-op-Code-0.2.0-windows-x64-portable.tar.xz`** | 相同的 Windows 便携内容，采用 XZ 压缩                          |
| **`coop-server-0.2.0-linux-x86_64-musl.tar.zst`**  | Linux / WSL2 独立服务端，附 `systemd` 用户服务单元             |
| **`embedded-browser-win-x64.tar.zst`**             | 可选 CEF 扩展，搭配同页 `manifest.json` 与 `manifest.json.sig` |

安装前可使用同页附带的 `SHA256SUMS.txt` 校验完整性：

```powershell
# Windows PowerShell 校验安装包 SHA-256
Get-FileHash .\Co-op-Code-0.2.0-windows-x64-setup.exe -Algorithm SHA256
```

- **旧版升级**。关闭旧版后运行安装程序。首次默认启动会根据会话、配置和最近活动选择数据目录。选中旧目录后，桌面端和服务端会原地读写，并将选择记入 `%USERPROFILE%\.coop-code\home-pointer.json`。请保留原目录。两边的历史不会自动合并。[查看目录选择和隔离方法](docs/user/install.md#data-directory-and-upgrading)
- **SmartScreen 提示说明**：个人开源构建未捆绑商业代码签名证书；核对 `SHA256SUMS.txt` 一致后，首次启动如遇 Windows SmartScreen 提示，点击「更多信息 -> 仍要运行」即可。

---

## 可选签名版 Chromium 135 内置浏览器扩展

桌面端默认运行零额外体积的系统 WebView2 引擎；若需要跨平台一致的 Chromium 135 渲染与**零 TCP 端口匿名管道 CDP 自动化**，打开 **设置 -> 集成（Integrations）-> 浏览器引擎与扩展（Browser engine & extensions）**：

1. **在线一键部署**：点击 **Download**，客户端自动从 GitHub Releases 拉取签名清单并支持 HTTP `206 Range` 断点续传下载扩展包。
2. **离线隔离环境导入**：将 `embedded-browser-win-x64.tar.zst`、`manifest.json`、`manifest.json.sig` 放在同一本地文件夹，点击 **Import .tar.zst** 即可离线部署。
3. **Ed25519 + SHA-256 双重安全门禁**：客户端内置官方 Ed25519 验签公钥（`373bf4a214c0b76a18f76bd0268cab86db8d0ac085da21925961ef6aaaa224c3`），解压前强制完成签名校验、协议版本防降级与压缩包流式 `SHA-256` 校验。
4. **免重启热切换与一键卸载**：拨动 **Hot-swap to CEF** 即可保存当前标签页/Cookie 快照并实时切换引擎；点击 **Uninstall** 通过 Win32 Job Object 排空渲染进程树并彻底移除扩展文件（零文件锁残留）。

---

## 从源码构建与直接运行（Run from Source）

### 环境要求

- **Rust**: 当前稳定版（Edition 2024，`cargo` / `clippy`；Windows GNU 或 MSVC 工具链均可）
- **C++20 工具链**: `CMake 3.24+`、`Ninja`、MSVC 2022 / MinGW-w64 GCC 14+ / Linux GCC 13+
- **前端工具链**: Node.js `26.13.1`、`pnpm 12.14.0`（或通过 `vp 1.8+` 自动管理）与 Python `3.11+`
- **首次联网构建依赖**: Cargo 拉取 crates.io 依赖；`native-cpp/speech-engine` 通过 CMake FetchContent 自动下载并校验 `whisper.cpp v1.8.2`；Windows 上 `coop-ffi-desktop-os/build.rs` 会自动下载并校验 `Microsoft.Web.WebView2 1.0.2903.40` NuGet 包到 `.cache/webview2-sdk/`（离线环境可用 `COOP_WEBVIEW2_SDK_PACKAGE` 指向本地 `.nupkg`）。

### Windows x64：从空目录构建并直接启动（PowerShell）

先安装 Git、Vite+、Rust、CMake、Ninja、MinGW-w64 和系统 WebView2 Runtime。确保 `gcc`、`g++`、`ninja` 均在 `PATH`。以下命令使用 GNU 工具链，Cargo 构建脚本会编译所需的 C++ 静态库。

```powershell
git clone --branch v0.2.0 --depth 1 https://github.com/Willen131/Co-op-Code-PRO.git
Set-Location Co-op-Code-PRO
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup override set stable-x86_64-pc-windows-gnu
vp install --frozen-lockfile
Push-Location apps/web
vp build
Pop-Location
cargo build --locked --release -p coop-server -p coop-desktop
$env:COOP_CODE_HOME = Join-Path $PWD '.tmp/source-home'
& .\target\release\coop-desktop.exe --home-dir $env:COOP_CODE_HOME --server-bin "$PWD\target\release\coop-server.exe" --assets-dir "$PWD\apps\web\dist" --port 3773
```

桌面端会启动同一构建目录中的服务端。首次验证可在最后一行追加 `--exit-after-ms 15000`，通过 `Start-Process -Wait -PassThru` 查看退出码。正常使用时省略该参数。请保留独立的数据目录；不要将开发构建指向正式安装的数据目录。

如果 MinGW 的 CMake 下载时报证书错误 `status_code: 60`，可先用 Windows 系统证书库下载源码，再执行上面的 `cargo build`。CMake 会根据仓库锁定的 SHA-256 校验压缩包。

```powershell
New-Item -ItemType Directory -Force .cache/whisper-src | Out-Null
curl.exe -fsSL https://codeload.github.com/ggml-org/whisper.cpp/tar.gz/refs/tags/v1.8.2 -o .cache/whisper-src/whisper.tar.gz
```

### Bash：分步构建与独立服务端

```bash
# 1. 安装前端依赖并构建 Web 静态资源 (apps/web/dist)
vp install --frozen-lockfile
vp --filter @coop-code/web build
# 等价: pnpm install --frozen-lockfile && pnpm --filter @coop-code/web build

# 2. 校验五层架构 DAG + 契约台账
cargo xtask arch
cargo xtask contracts

# 3. 编译 C++20 静态原生库（speech-engine / os-capture / media-recorder）
cmake -S . -B build/native-cpp -G Ninja -DCMAKE_BUILD_TYPE=Release
cmake --build build/native-cpp --parallel

# 4. 编译纯 Rust 正式版核心双二进制 (coop-server + coop-desktop)
cargo build --release -p coop-server -p coop-desktop

# 5a. 直接从源码产物启动桌面工作台（Windows；已构建前端 + 双二进制）
#     以独立数据目录隔离测试，避免触碰已有用户数据：
./target/release/coop-desktop.exe \
  --home-dir ./.coop-code \
  --server-bin ./target/release/coop-server.exe \
  --assets-dir ./apps/web/dist \
  --port 3773

# 5b. 或仅启动无头服务端（默认 127.0.0.1:3773 回环监听）
./target/release/coop-server.exe serve \
  --home-dir ./.coop-code \
  --host 127.0.0.1 --port 3773 \
  --static-assets-dir ./apps/web/dist
```

> 提示：不传参数直接运行 `coop-desktop` 时，它会按可执行文件所在目录查找同级的 `coop-server(.exe)` 与 `resources/web`，因此也可用 `scripts/build-release-v0.2.0.py` 生成标准发布布局（并用 `cargo xtask package` 校验发布元数据）后直接双击运行。`coop-desktop --exit-after-ms 8000` 可用于自动化冒烟验证后自动干净退出（`exit=0`）。

---

## v0.2.0 热修说明

Preview 和 WebChat 的“跟随系统”会随宿主外观实时切换。单独指定的深色或浅色保持不变。点击内嵌网页可收起应用右键菜单。

桌面和网页共用主题右键菜单。运行、思考和审批指示器在可见时持续播放，隐藏窗口、滚出视口或开启减少动态效果时暂停。Preview 和 WebChat 在首次导航前设置浏览器底色。

Windows 桌面端与服务端共享 [`home_resolution.rs`](core/crates/coop-sqlite/src/home_resolution.rs) 原地接管旧版数据目录并将选择写入 `%USERPROFILE%\.coop-code\home-pointer.json`，不再执行目录复制或弹出迁移进度窗。首次升级数据库结构前创建的 `.pre-rust.bak` 备份若达到或超过 256 MiB，会校验文件头、分页、表结构并抽查核心表；这项检查不能发现所有数据页损坏。请保留原目录，确认会话完整后再处理旧数据。

## English Overview

**Co-op Code PRO (`v0.2.0`)** is a local-first, offline-ready multi-agent coding workbench powered by **Pure Rust (Edition 2024, 28 layered crates + `xtask` tooling) + 3 C++20 static SIMD libraries + Native System WebView Host**, completely eliminating bundled Electron and Node.js backend runtimes:

- **Initial Windows benchmark** (33.99 MiB combined binaries). With 2,110 threads, six uninstrumented WebView2 processes used 189.20 MiB RSS / 105.39 MiB USS at 150 seconds. Local WebSocket traffic was 0 B/s over a 30-second idle sample. Switching threads preserved the scroll anchor in 57–89 ms. The 26-page settings pass recorded zero long tasks.
- **11 built-in coding agent drivers** (Codex, Claude Code, Cursor, Antigravity, OpenCode, Kiro, Grok, Pi, Muse Code, fx, ACP Registry incl. Gemini CLI), **101 tiered MCP tools**, **7 SCM forges + Linear**, **statically embedded `whisper.cpp` AVX2/F16C speech engine** (auto-unloads after 5 min idle), and **zero-Node WSL2/SSH static `musl` server push**.
- The Windows and Linux packages are built from the same release tag. [Build from source](docs/operations/release.md) to reproduce the release layout. Download official installers and verify checksums on the **[v0.2.0 Releases Page](https://github.com/Willen131/Co-op-Code-PRO/releases/tag/v0.2.0)**, or inspect the full 5-layer module ledger in [`CODEBASE_MAP.md`](CODEBASE_MAP.md).

---

## 文档与许可证

- **模块与架构地图**：[`CODEBASE_MAP.md`](CODEBASE_MAP.md) · [`docs/internals/overview.md`](docs/internals/overview.md)
- **使用指南**：[安装与 Provider 配置](docs/user/install.md) · [权限模式](docs/user/permission-modes.md) · [代码托管与 PR](docs/user/source-control.md) · [远端与手机协同](docs/user/remote-access.md)
- **开源许可**：Co-op Code PRO 基于 MIT 许可证开源（见 [`LICENSE`](LICENSE)），衍生自 T3 Tools Inc. 以 MIT 许可发布的 [T3 Code](https://github.com/pingdotgg/t3code)；第三方开源组件声明见 [`THIRD-PARTY-NOTICES.txt`](THIRD-PARTY-NOTICES.txt)。
