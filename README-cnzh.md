<div align="center">

# Gateterm

**跨平台终端与 AI Agent 工作台：会话常驻、多端无损续接、原生支持 Coding Agent。**

<sub>纯 Rust 服务端与协议核心 · 托盘宿主与 Web 端 (`clients/desktop-web` · `clients/web`) · Android 原生客户端 (`clients/android`) · iOS 原生客户端 (`clients/ios`) · 原生 GPU 桌面端预览 (`clients/desktop-native`)</sub>

<br />

[![Rust](https://img.shields.io/badge/Rust-2024%20Edition-orange)](#)
[![Recommended Desktop](https://img.shields.io/badge/Desktop-desktop--web%20%28%E6%8E%A8%E8%8D%90%29-3FDD8C)](clients/desktop-web)
[![Clients](https://img.shields.io/badge/Clients-Web%20%C2%B7%20Android%20%C2%B7%20iOS%20%C2%B7%20Native%20%28WIP%29-blue)](#)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE.md)

<a href="https://apps.apple.com/app/id6850612974"><img src="docs/assets/app-store-badge-zh.svg" alt="在 App Store 下载" width="142" align="middle" /></a>&nbsp;&nbsp;
<a href="https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android"><img src="https://play.google.com/intl/zh-cn/badges/static/images/badges/zh-cn_badge_web_generic.png" alt="在 Google Play 下载" width="174" align="middle" /></a>

<sub>[English](README.md) · 简体中文</sub>

<br />

![Gateterm Banner](docs/assets/banner.png)

</div>

---

## 为什么做这个

**shell、PTY 进程与屏幕状态由后台常驻的 `gateterm-server` 持有，而不是某一个窗口或网页标签。**

- **极致轻量与常驻** — 单一静态二进制守护进程托管会话；关掉浏览器标签、退出客户端窗口或切走手机 App，后台任务与 Agent 照常运行。
- **浏览器优先的桌面体验 (`gateterm-desktop-web` + `clients/web`)** — Windows、macOS 与 Linux 首推方案。轻量常驻系统托盘并内嵌 `gateterm-server`，在任意浏览器中打开 WebGL 加速的终端工作台，支持 5 态停靠侧边栏/标签栏、丰富主题与内置字体、网页端扫码配对以及退出时保存并恢复会话。
- **AI Coding Agent 深度感知与 MCP 接入** — 原生支持 Claude Code、Codex、OpenCode、GitHub Copilot、pi、Grok 与 Antigravity CLI（同时支持任意脚本或远端 Shell 通过 **OSC 7501** 带内上报状态）：实时状态、未读完成标记与进度条、远程工具审批、Markdown 结构化对话视图（Chat View）、只读远程文件/图片/HTML 预览、历史会话检索恢复，以及内置 Streamable HTTP **MCP** 服务（`/mcp`）。
- **全平台随时接管** — 在电脑上启动 Coding Agent，出门通过 Android / iOS 原生客户端或 Gateterm Cloud 推送随时查看进度、审批工具调用、预览生成的截图或 HTML 报告，随时无缝接管会话。

## Release 构建产物与界面预览

每个 [GitHub Release](../../releases) 均提供以下四类预编译构建产物，可按机器角色按需选型。**桌面端日常使用请优先选择 `gateterm-desktop-web`**——它是当前最成熟、测试最充分的主力桌面方案。

| 构建产物 | 支持平台 | 包含内容 | 适用场景 |
| :--- | :--- | :--- | :--- |
| **`gateterm-desktop-web`** *（推荐）* | Windows (`x86_64` `.zip`)<br/>macOS (`aarch64`, `x86_64` 已签名公证 `.dmg`)<br/>Linux (`x86_64` `.tar.gz`) | 轻量系统托盘宿主 + 三标签原生设置窗口（`常规` / `AI 集成` / `Cloud 账号`） + 内嵌 Web 端 + 签名自动更新 + 退出会话保存与恢复 | **Windows、macOS 与 Linux 桌面端首选**：在浏览器中获得最完整的终端体验，托盘一键管理本机 AI Agent 钩子，并通过网页端轻松为手机扫码配对 |
| **`gateterm-server`** | Linux (`x86_64`, `aarch64` `.tar.gz`)<br/>Windows (`x86_64` `.zip`)<br/>macOS (`aarch64`, `x86_64` `.tar.gz`) | 纯命令行单一静态二进制守护进程（已内嵌完整 `clients/web` 前端），内置交互式 `agents` CLI 引导与 Streamable HTTP `/mcp` | 远程服务器、云开发机、Linux 主机与 NAS：既可直接用浏览器打开，也可供手机端或桌面端远程连接 |
| **`gateterm-android`** | Android (`arm64-v8a` `.apk`) 及 [Google Play](https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android) | Jetpack Compose 原生客户端，支持扫码配对、多服务器管理、触控优先手势、Agent 自适应快捷键栏、Chat View Markdown 与远程文件/图片/HTML 查看器 | 出门在外随时查看 Agent 进度、一键审批工具调用（`允许` / `拒绝`）、预览产出文件或在手机上接管会话 |
| **`gateterm-desktop-native`** *（开发中）* | Windows (`x86_64` `.zip`)<br/>macOS (`aarch64`, `x86_64` 已签名公证 `.dmg`)<br/>Linux (`x86_64` `.tar.gz`) | 实验性原生 GPU 终端工作台 (`gpui` + `gpui-kit` + `alacritty_terminal`) + 内置本地 `gateterm-server` + 多远程节点侧边栏 + N 叉等分分屏 | **早期预览与尝鲜测试** — 仍在积极开发中，测试覆盖较 `gateterm-desktop-web` 更少 |

移动端也可以直接从应用商店安装：[App Store](https://apps.apple.com/app/id6850612974)（iPhone 与 iPad，iOS 17 及以上）和 [Google Play](https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android)。

### 1. 托盘服务端宿主 (`gateterm-desktop-web`) 与内嵌 Web 终端 (`clients/web`) — 推荐

`gateterm-desktop-web` 常驻 Windows、macOS 与 Linux（StatusNotifierItem）系统托盘，原生设置窗口分为三个选项卡（**常规**、**AI 集成**、**Cloud 账号**），集中管理监听与「打开 Web 客户端」局域网/VPN 地址、自定义机器命名（`web_title`）、一键安装 AI Agent 钩子、签名自动更新以及退出时的三选一会话保存恢复。

移动端二维码配对已从托盘设置迁移至 Web 客户端的 **设置 → 扫码连接**，直接复用当前浏览器访问地址（支持局域网 IP、Tailscale/VPN、HTTPS 与反向代理子路径），无需服务端猜测网卡地址：

| 内嵌 Web 终端工作台 (`clients/web` / `gateterm-server`) | Web 设置 → 扫码连接（Mobile QR） |
| :---: | :---: |
| ![gateterm Web 端](docs/assets/web-client.png) | ![gateterm Web 设置扫码连接](docs/assets/web-mobile-qr-cnzh.png) |

### 2. 原生 GPU 桌面工作台 (`gateterm-desktop-native`) — 开发中

> [!WARNING]
> **`gateterm-desktop-native` 目前仍在积极开发中，测试范围较 `gateterm-desktop-web` + `clients/web` 有限。** 日常主力使用推荐选择 `gateterm-desktop-web`。

启动即自动拉起内置本地 `gateterm-server`，采用原生 GPU 渲染（`gpui` + `gpui-kit` + `alacritty_terminal`），支持在左侧边栏集中管理本机与多台远程服务器节点：

![gateterm-desktop-native 桌面工作台](docs/assets/desktop-native.png)

## 有什么 (`What's inside`)

| 模块 | 核心能力 |
| :--- | :--- |
| **托盘服务端宿主 (`clients/desktop-web`) *（推荐）*** | 面向 Windows、macOS 与 Linux 的轻量托盘常驻进程 · 三标签原生设置（`常规` / `AI 集成` / `Cloud 账号`） · 可选局域网/VPN Web 访问地址与机器命名（`web_title`） · 首次运行 Agent 钩子引导 · 退出三选一会话快照保存与重启恢复 · 内置 Ed25519 签名自动更新（macOS 经 Developer ID 签名与公证） |
| **内嵌 Web 终端工作台 (`clients/web`)** | 零配置编入 `gateterm-desktop-web` 与 `gateterm-server` · WebGL 渲染、完整 iTerm2 配色目录与 3 款内置字体（`JetBrains Mono`、`Google Sans Code`、`Zed Mono`） · 5 态可停靠侧边栏/标签栏（左 / 右 / 上 / 下 / 隐藏）并支持拖拽调宽 · **扫码连接**与一键 **MCP** 配置页 · OSC 52 与 Kitty OSC 5522 剪贴板同步 |
| **Agent 感知、OSC 7501 与远程审批** | 逐会话品牌图标、实时状态（`Waiting` / `Working` / `Thinking` / `Error` / `Idle`）、**未读完成**标记、行内**进度条**与状态详情 · 同时支持 CLI 钩子与带内 **OSC 7501 程序状态协议**（Hook 优先仲裁） · 顶部审批横幅（**允许** / **拒绝** / 选择题答复 / 跳转会话） · 会话自动命名 |
| **结构化对话视图 (`Chat View`)** | 随时将运行 Agent 的会话在「终端画面」与「结构化消息流」间切换 · 终端风 Markdown 渲染、独立展示 `Thinking` / `ToolUse` / `ToolResult`、仅看用户消息筛选与跳转、自动回溯加载至最近一条用户提问 |
| **远程文件、图片与 HTML 查看器** | Web、Android、iOS 与 Desktop Native 四端统一的只读模态查看器 · 支持点击 Chat View Markdown 链接/图片、终端 OSC 8 `file://` 链接或通过「打开文件路径」快捷键直达 · 支持图片缩放、Markdown 文档、带行号代码定位（`#L10-L20`）与沙箱隔离的 HTML 报告预览（`/preview/{ticket}/*`） |
| **Agent 历史会话与恢复** | 检索宿主机已有的 Claude Code、Codex、OpenCode、GitHub Copilot、pi、Grok 与 Antigravity 记录（含在 Gateterm 之外启动的对话） · 按 Agent 与工作目录筛选、搜索标题/路径、预览对话并一键在原目录恢复 |
| **Streamable HTTP MCP、内置 CLI 与会话 API** | 内置无状态 `/mcp` 端点（及 `/api/sessions/*` REST API）与内嵌 `<binary> cli` 命令行（`gateterm-server` / `gateterm-desktop-web` / `gateterm-desktop-native`），支持零参数本机实例自动发现以及 `--url` / `--token` 远程控制，方便 Coding Agent 或脚本读屏、发送文本/按键、新建会话与处理待审批请求 · 执行 `<binary> cli --help` 或在 **设置 → MCP** 一键复制通用 JSON、Claude Code、Codex 与 `curl` 预设 |
| **智能启动菜单 (`Launchers`)** | 点击 **+** 打开按来源分组的可筛选菜单 · 自动发现系统默认 Shell、`config.toml` 自定义项、macOS **iTerm2** Profile 与 **Windows Terminal** 配置 |
| **移动端客户端 (`clients/android`, `clients/ios`)** | Android 原生客户端（Kotlin + Jetpack Compose，上架 [Google Play](https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android) 与 GitHub Releases）及 iOS / iPadOS 原生客户端（`clients/ios`，SwiftUI + UIKit，上架 [App Store](https://apps.apple.com/app/id6850612974)），支持扫码配对、触控优先终端手势、Agent 自适应快捷键栏、Chat View Markdown 与远程文件/图片/HTML 预览 |
| **原生 GPU 桌面工作台 (`clients/desktop-native`) *（开发中）*** | 实验性 Rust + `gpui` / `gpui-kit` + `alacritty_terminal` 桌面客户端，内置本地服务端、多远程服务器连接、N 叉等分分屏与终端内回滚搜索 |
| **Gateterm Cloud *（可选）*** | 当 Agent 进入等待确认或任务完成时向手机发送实时推送 · 零终端数据与访问 Token 经过中继 |

## 支持的 Agent

通过 `gateterm-desktop-web` 的 **托盘设置 → AI 集成**，或在独立服务端执行 `gateterm-server agents setup` 一键安装对应钩子后，即可解锁实时状态、远程工具审批、结构化聊天视图与历史会话恢复。任意脚本、SSH 会话或 CLI 也可无需安装钩子，直接通过 **OSC 7501** 上报状态与进度。

| Agent | 实时状态感知 | 远程工具审批 (`Allow`/`Deny`) | 结构化对话视图 (`Chat View`) | 历史会话检索与恢复 (`Resume`) |
| :--- | :---: | :---: | :---: | :---: |
| **Claude Code** | ✓ | ✓ | ✓ | ✓ |
| **Codex** | ✓ | ✓ | ✓ | ✓ |
| **OpenCode** | ✓ | ✓ | ✓ | ✓ |
| **GitHub Copilot (`copilot`)** | ✓ | ✓ | ✓ | ✓ |
| **pi** | ✓ | — | ✓ | ✓ |
| **Grok (`grok`)** | ✓ | — | ✓ | ✓ |
| **Antigravity (`agy`)** | ✓ | — | ✓ | ✓ |

## 哲学

一把省内存的瑞士军刀，并且坚持只做一把瑞士军刀：

- **小巧**：服务端单一静态二进制、单进程、常驻内存占用极小；
- **克制**：用最小功能集满足需求，把它做好；
- **不做 all-in-one**：窗口管理属于客户端；Gateterm 提供轻量的只读文件/图片/HTML 预览来方便查看 Agent 产出，但不会把编辑器或完整文件管理器重复造进 server。

## 快速开始

### 方式一：托盘服务端宿主 (`clients/desktop-web`) — 推荐

在 Windows、macOS 或 Linux 上，最省心的方式是直接从 [GitHub Releases](../../releases) 下载 `gateterm-desktop-web` 预编译包，或从源码编译运行（环境已安装 Node.js/npm 时会自动构建内嵌的 `clients/web`）：

```sh
cargo run --release -p gateterm-desktop-web

# 在任意终端中直接操控运行中的本机实例（零参数自动发现）：
gateterm-desktop-web cli --help
gateterm-desktop-web cli list-sessions
```

> **Windows 提示**：`gateterm-desktop-web` 与 `gateterm-desktop-native` 属于 GUI 子系统程序，在交互式 `cmd.exe` 中执行后会立刻返回提示符，如需同步等待输出请重定向/管道输出，或改用 `gateterm-server cli`。

启动后点击托盘图标里的 **打开 Web 客户端** 即可在浏览器中使用终端，在 **托盘设置 → AI 集成** 管理 Agent 钩子，并在 **Web 设置 → 扫码连接** 为手机端扫码配对。

### 方式二：独立守护进程 (`gateterm-server`)

适合远程 Linux 服务器、云开发机与无头主机：

```sh
cargo run --release -p gateterm-server
# 启动日志会打印完整访问 URL，直接在浏览器打开或粘贴到客户端即可：
#     http://127.0.0.1:7683/#token=<本次随机 token>

# 通过命令行交互式管理本机 AI Agent 钩子：
gateterm-server agents setup

# 使用内置 CLI 操控本机（自动发现）或远程 Gateterm 实例：
gateterm-server cli --help
gateterm-server cli list-sessions
gateterm-server cli --url http://host:7683 --token <token> status
```

### 方式三：原生 GPU 桌面工作台 (`clients/desktop-native`) — 开发中

> 目前仍在积极开发中且测试较少，日常使用建议优先选择 `gateterm-desktop-web`。

`clients/desktop-native` 启动时默认在进程内拉起内置本地 `gateterm-server`，同时支持连接任意远程 `gateterm-server` 节点：

```sh
cd clients/desktop-native
GATETERM_SKIP_WEB_BUILD=1 cargo run --release

# 内置无头 CLI（零参数本机自动发现，或通过 --url / --token 访问远程实例）：
gateterm-desktop-native cli --help
```

### 移动端客户端 (`clients/android` 与 `clients/ios`)

- **Android (`clients/android`)**：可直接从 [Google Play](https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android) 或 [GitHub Releases](../../releases) 安装，也可使用 JDK 17 与 Android SDK 36 本地构建（Windows 使用 `gradlew.bat`）：

  ```sh
  cd clients/android
  ./gradlew :app:assembleDebug :app:testDebugUnitTest
  adb install -r app/build/outputs/apk/debug/app-debug.apk
  ```

  用局域网或 VPN 地址在浏览器打开 Web 客户端，进入 **设置 → 扫码连接** 扫描二维码，或粘贴服务器访问链接即可连接。

- **iOS / iPadOS (`clients/ios`)**：可直接从 [App Store](https://apps.apple.com/app/id6850612974) 安装（iPhone 与 iPad，iOS 17 及以上），或使用 Xcode 26 与 XcodeGen 从源码构建，详见 [`clients/ios/README.md`](clients/ios/README.md)。

## 路线图

1. **打磨 Web 与移动端体验**：持续完善 Web 端（`clients/web`）、Android 与 iOS / iPadOS 客户端，并把同一套协议带到更多平台；
2. **成熟化原生 GPU 桌面端**：持续完善与测试 `clients/desktop-native`，逐步达到与 `gateterm-desktop-web` 齐平的日常可用度；
3. **深化 Agent 与 MCP 协同**：持续扩展实时状态、OSC 7501、远程审批、结构化聊天与多 Agent MCP 编排能力；
4. **不做完整文件管理器或编辑器**：只读产出预览保持轻量，完整编辑与文件管理始终交由会话中的 shell 完成。

---

<div align="center">
<sub>

基于 Rust、[`xterm.js`](https://xtermjs.org/)、[`egui`](https://github.com/emilk/egui)、[`gpui`](https://github.com/zed-industries/zed) 与 [`alacritty_terminal`](https://github.com/alacritty/alacritty) 构建 · [架构与设计说明](DESIGN.md) · [MIT 许可证](LICENSE.md)

</sub>
</div>
