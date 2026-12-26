<div align="center">

# Gateterm

**A cross-platform terminal & AI Agent workbench: persistent sessions, seamless resume, native agent awareness.**

<sub>Pure Rust server & protocol · Tray Host & Web (`clients/desktop-web` · `clients/web`) · Native Android (`clients/android`) · Native iOS (`clients/ios`) · GPU Desktop Preview (`clients/desktop-native`)</sub>

<br />

[![Rust](https://img.shields.io/badge/Rust-2024%20Edition-orange)](#)
[![Recommended Desktop](https://img.shields.io/badge/Desktop-desktop--web%20%28Recommended%29-3FDD8C)](clients/desktop-web)
[![Clients](https://img.shields.io/badge/Clients-Web%20%C2%B7%20Android%20%C2%B7%20iOS%20%C2%B7%20Native%20%28WIP%29-blue)](#)
[![License](https://img.shields.io/badge/license-MIT-blue)](LICENSE.md)

<a href="https://apps.apple.com/app/id6850612974"><img src="docs/assets/app-store-badge-en.svg" alt="Download on the App Store" width="156" align="middle" /></a>
<a href="https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android"><img src="https://play.google.com/intl/en_us/badges/static/images/badges/en_badge_web_generic.png" alt="Get it on Google Play" width="200" align="middle" /></a>

<sub>English · [简体中文](README-cnzh.md)</sub>

<br />

![Gateterm Banner](docs/assets/banner.png)

</div>

---

## Why

**A background server owns your shells, PTY processes, and screen state — not a window or browser tab.**

- **Memory-frugal & persistent** — A tiny single-binary daemon hosts your sessions. Close the browser tab, quit a client window, or switch away on your phone — your shells and coding agents keep running.
- **Browser-first desktop experience (`gateterm-desktop-web` + `clients/web`)** — Recommended on Windows, macOS, and Linux. Runs quietly in the system tray with an embedded `gateterm-server`, opens a fast WebGL terminal workbench in any browser with 5-way dockable sidebar/tabs, themes, bundled fonts, QR pairing, and quit session save/restore.
- **Agent-aware & MCP-ready** — First-class integration with Claude Code, Codex, OpenCode, GitHub Copilot, pi, Grok, and Antigravity CLI (plus in-band **OSC 7501** status for any script or remote shell): live status, unread-done & progress indicators, remote tool approval, Structured Chat View with Markdown, read-only remote file/image/HTML previews, session history & resume, and a built-in Streamable HTTP **MCP** server (`/mcp`).
- **Take over from any device** — Start a coding agent on your workstation, then check progress, approve tool calls, inspect generated screenshots/HTML reports, or resume sessions from the native Android or iOS client with optional Gateterm Cloud push notifications.

## Release builds & screenshots

Each [GitHub Release](../../releases) publishes four prebuilt packages so you can pick the deployment model that fits each machine. **For desktop use, start with `gateterm-desktop-web`** — it is the primary, most thoroughly tested desktop workflow.

| Release Package | Platforms | What It Includes | Best For |
| :--- | :--- | :--- | :--- |
| **`gateterm-desktop-web`** *(Recommended)* | Windows (`x86_64` `.zip`)<br/>macOS (`aarch64`, `x86_64` signed & notarized `.dmg`)<br/>Linux (`x86_64` `.tar.gz`) | Lightweight system-tray server host + 3-tab native settings window (`General`, `Agents`, `Cloud`) + embedded Web UI + signed self-updater + quit session save/restore | **Recommended desktop setup** on Windows, macOS, and Linux: mature Web workbench in your browser, one-click host AI hook management, and effortless mobile QR pairing |
| **`gateterm-server`** | Linux (`x86_64`, `aarch64` `.tar.gz`)<br/>Windows (`x86_64` `.zip`)<br/>macOS (`aarch64`, `x86_64` `.tar.gz`) | Headless single-binary daemon with the Web client (`clients/web`) compiled in, interactive `agents` CLI onboarding, and Streamable HTTP `/mcp` | Remote servers, cloud devboxes, Linux hosts, and NAS — access directly in any browser or connect from mobile / desktop clients |
| **`gateterm-android`** | Android (`arm64-v8a` `.apk`) & [Google Play](https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android) | Native Jetpack Compose client with QR pairing, multi-server connections, touch-first gestures, agent-adaptive shortcut bar, Chat View Markdown, and remote file/image/HTML viewer | Monitoring coding agents on the go, approving tool calls (`Allow` / `Deny`), previewing agent outputs, and resuming sessions from your phone |
| **`gateterm-desktop-native`** *(In Development)* | Windows (`x86_64` `.zip`)<br/>macOS (`aarch64`, `x86_64` signed & notarized `.dmg`)<br/>Linux (`x86_64` `.tar.gz`) | Experimental native GPU terminal workbench (`gpui` + `gpui-kit` + `alacritty_terminal`) + embedded local `gateterm-server` + multi-server sidebar + N-ary equal split panes | **Early preview & testing** — still under active development and less tested than `gateterm-desktop-web` |

The mobile clients are also in the stores: [App Store](https://apps.apple.com/app/id6850612974) (iPhone & iPad, iOS 17+) and [Google Play](https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android).

### 1. Tray Server Host (`gateterm-desktop-web`) & Embedded Web Client (`clients/web`) — Recommended

`gateterm-desktop-web` sits quietly in the system tray on Windows, macOS, and Linux (StatusNotifierItem), managing host-side settings across three native tabs (**General**, **Agents**, and **Cloud**) — including a selectable LAN/VPN address for **Open web client**, custom machine naming (`web_title`), one-click AI Agent hook installation, signed self-updates, and 3-way quit session save/restore.

Mobile QR pairing has moved out of tray settings and now lives directly inside the Web Client under **Settings → Mobile QR**, reusing your active browser URL (LAN IP, Tailscale/VPN, HTTPS, or reverse-proxy subpath) with zero host-side guesswork:

| Embedded Web Client (`clients/web` / `gateterm-server`) | Web Settings → Mobile QR Pairing |
| :---: | :---: |
| ![gateterm web client](docs/assets/web-client.png) | ![gateterm web settings mobile qr](docs/assets/web-mobile-qr.png) |

### 2. Native GPU Desktop Workbench (`gateterm-desktop-native`) — In Development

> [!WARNING]
> **`gateterm-desktop-native` is still under active development and has received significantly less testing than `gateterm-desktop-web` + `clients/web`.** For daily work, we recommend using `gateterm-desktop-web`.

Starts an embedded local `gateterm-server` automatically on launch, renders terminals natively via GPU (`gpui` + `gpui-kit` + `alacritty_terminal`), and connects to multiple remote `gateterm-server` hosts from a unified sidebar:

![gateterm-desktop-native workbench](docs/assets/desktop-native.png)

## What's inside

| Area | Capabilities |
| :--- | :--- |
| **Tray Server Host (`clients/desktop-web`) *(Recommended)*** | Lightweight tray-resident server for Windows, macOS & Linux · 3-tab native settings (`General` / `Agents` / `Cloud`) · Configurable LAN/VPN web open address & machine title (`web_title`) · First-run agent hooks onboarding · 3-way quit session save & startup restore · Built-in Ed25519-signed self-updater (Developer ID signed & notarized on macOS) |
| **Embedded Web Workbench (`clients/web`)** | Compiled directly into `gateterm-desktop-web` & `gateterm-server` · WebGL terminal renderer with iTerm2 color-scheme catalog & 3 bundled fonts (`JetBrains Mono`, `Google Sans Code`, `Zed Mono`) · 5-way dockable sidebar/tab bar (`Left` / `Right` / `Top` / `Bottom` / `Hidden`) with drag-to-resize · **Mobile QR** pairing tab & one-click **MCP** setup tab · OSC 52 & Kitty OSC 5522 clipboard sync |
| **Agent Awareness, OSC 7501 & Remote Approval** | Per-session brand icons, live status (`Waiting` / `Working` / `Thinking` / `Error` / `Idle`), **unread-done** indicators, inline **progress bar** & status detail · Supports both CLI hooks and in-band **OSC 7501 Program Status** (with Hooks Win arbitration) · Top approval banner (**Allow** / **Deny** / choice prompts / focus session) · Automatic session naming |
| **Structured Chat View (`Chat View`)** | Switch any active agent session between its terminal screen and a structured message stream · Terminal-styled Markdown rendering, `Thinking` / `ToolUse` / `ToolResult` blocks, user-message filter & jump-to-message, and auto-loading back to the last user prompt |
| **Remote File, Image & HTML Viewer** | Read-only modal/sheet previewer across Web, Android, iOS, and Desktop Native · Triggered by Chat View Markdown links/images, terminal OSC 8 `file://` links, or the **Open File Path** modal · Views images (with zoom), Markdown docs, line-numbered code (`#L10-L20`), and sandboxed HTML reports (`/preview/{ticket}/*`) |
| **Agent Session History & Resume** | Browse host-side Claude Code, Codex, OpenCode, GitHub Copilot, pi, Grok, and Antigravity records (including sessions started outside Gateterm) · Filter by agent or workspace, search titles/directories, preview transcripts, and resume in one click |
| **Streamable HTTP MCP, Built-in CLI & Session API** | Built-in stateless `/mcp` endpoint (plus `/api/sessions/*` REST API) and an embedded `<binary> cli` interface (`gateterm-server` / `gateterm-desktop-web` / `gateterm-desktop-native`) with zero-arg local instance discovery and `--url` / `--token` remote access so coding agents or scripts can inspect screens, send input/keys, spawn sessions, and handle pending approvals · Run `<binary> cli --help` or copy presets in **Settings → MCP** (generic JSON, Claude Code, Codex, `curl`) |
| **Smart Launchers** | Clicking **+** opens a filterable menu grouped by provider: default shells, custom `config.toml` entries, macOS **iTerm2** profiles, and **Windows Terminal** profiles |
| **Mobile Clients (`clients/android`, `clients/ios`)** | Native Android app (Kotlin + Jetpack Compose, on [Google Play](https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android) & GitHub Releases) and native iOS / iPadOS app (`clients/ios`, SwiftUI + UIKit, on the [App Store](https://apps.apple.com/app/id6850612974)) with QR pairing, touch-first gestures, agent-adaptive shortcut bars, Chat View Markdown, and remote file/image/HTML previews |
| **GPU Desktop Workbench (`clients/desktop-native`) *(In Development)*** | Experimental Rust + `gpui` / `gpui-kit` + `alacritty_terminal` desktop client with embedded local server, multi-server remote connections, N-ary equal split panes, and in-terminal scrollback search |
| **Gateterm Cloud *(Optional)*** | Pushes mobile notifications when an agent enters `Waiting` or completes a turn · Zero terminal data or access tokens transit the relay |

## Supported agents

Install an agent's hook via **Desktop Tray Settings → Agents** (in `gateterm-desktop-web`) or `gateterm-server agents setup` (standalone daemon) to unlock live status, remote tool approval, Structured Chat View, and past session resume. Any script, SSH session, or CLI can also report status and progress directly without hooks via **OSC 7501**.

| Agent | Live Status | Remote Approval (`Allow`/`Deny`) | Structured Chat View | Past Session Resume |
| :--- | :---: | :---: | :---: | :---: |
| **Claude Code** | ✓ | ✓ | ✓ | ✓ |
| **Codex** | ✓ | ✓ | ✓ | ✓ |
| **OpenCode** | ✓ | ✓ | ✓ | ✓ |
| **GitHub Copilot (`copilot`)** | ✓ | ✓ | ✓ | ✓ |
| **pi** | ✓ | — | ✓ | ✓ |
| **Grok (`grok`)** | ✓ | — | ✓ | ✓ |
| **Antigravity (`agy`)** | ✓ | — | ✓ | ✓ |

## Philosophy

A memory-frugal Swiss Army knife — and it stays that way:

- **Small**: single static binary, one process, minimal resident footprint.
- **Restrained**: the minimum feature set that meets the need, done well.
- **Not all-in-one**: window management belongs to clients; Gateterm includes a lightweight read-only viewer for files, images, and HTML generated by agents, while anything a hosted shell should do (editors, full file managers) will not be rebuilt into the server.

## Quick start

### Option 1: Tray Server Host (`clients/desktop-web`) — Recommended

The easiest way to get started on Windows, macOS, or Linux is to download `gateterm-desktop-web` from [GitHub Releases](../../releases), or build and run it from source (automatically builds `clients/web` when Node.js/npm is installed):

```sh
cargo run --release -p gateterm-desktop-web

# Drive the running local instance from any terminal (zero-arg local discovery):
gateterm-desktop-web cli --help
gateterm-desktop-web cli list-sessions
```

> **Windows note:** Because `gateterm-desktop-web` and `gateterm-desktop-native` are GUI-subsystem executables, an interactive `cmd.exe` prompt returns immediately unless stdout is piped/redirected (or use `gateterm-server cli`).

From the tray icon, click **Open web client** to launch the Web terminal in your browser, manage AI Agent hooks under **Tray Settings → Agents**, and pair mobile devices under **Web Settings → Mobile QR**.

### Option 2: Standalone Daemon (`gateterm-server`)

Ideal for remote Linux servers, cloud devboxes, and headless hosts:

```sh
cargo run --release -p gateterm-server
# Prints ready-to-open URLs on startup:
#     http://127.0.0.1:7683/#token=<random token>

# Manage host AI Agent hooks interactively from the CLI:
gateterm-server agents setup

# Control local (auto-discovered) or remote Gateterm instances via the built-in CLI:
gateterm-server cli --help
gateterm-server cli list-sessions
gateterm-server cli --url http://host:7683 --token <token> status
```

### Option 3: Native GPU Desktop Workbench (`clients/desktop-native`) — In Development

> Still under active development with more limited testing. Use `gateterm-desktop-web` for daily reliability.

`clients/desktop-native` starts an embedded local `gateterm-server` in-process and can also connect to remote `gateterm-server` hosts:

```sh
cd clients/desktop-native
GATETERM_SKIP_WEB_BUILD=1 cargo run --release

# Built-in headless CLI (zero-arg local discovery, or --url / --token for remote hosts):
gateterm-desktop-native cli --help
```

### Mobile clients (`clients/android` & `clients/ios`)

- **Android (`clients/android`)**: Install from [Google Play](https://play.google.com/store/apps/details?id=ai.eclosion.gateterm.android) or [GitHub Releases](../../releases), or build locally with JDK 17 and Android SDK 36 (`gradlew.bat` on Windows):

  ```sh
  cd clients/android
  ./gradlew :app:assembleDebug :app:testDebugUnitTest
  adb install -r app/build/outputs/apk/debug/app-debug.apk
  ```

  Open the Web client via a LAN/VPN address and scan the QR code under **Settings → Mobile QR**, or paste the server access URL to connect.

- **iOS / iPadOS (`clients/ios`)**: Install from the [App Store](https://apps.apple.com/app/id6850612974) (iPhone & iPad, iOS 17+), or build from source with Xcode 26 and XcodeGen — see [`clients/ios/README.md`](clients/ios/README.md) (Chinese) for build and test steps.

## Roadmap

1. **Polish the Web & mobile experience.** Continue refining the Web workbench (`clients/web`), Android, and iOS / iPadOS clients, and bring the same protocol to more platforms.
2. **Mature the native GPU desktop client.** Stabilize, test, and bring `clients/desktop-native` up to daily-driver reliability alongside `gateterm-desktop-web`.
3. **Deeper agent & MCP workflows.** Expand live status, OSC 7501, remote approval, Chat View, and multi-agent MCP orchestration across clients.
4. **No full file manager or editor.** Read-only output previews stay lightweight; full editing and file management belong to the shell in your session.

---

<div align="center">
<sub>

Built on Rust, [`xterm.js`](https://xtermjs.org/), [`egui`](https://github.com/emilk/egui), [`gpui`](https://github.com/zed-industries/zed), and [`alacritty_terminal`](https://github.com/alacritty/alacritty) · [Architecture & Design](DESIGN.md) · [MIT License](LICENSE.md)

</sub>
</div>
