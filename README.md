# Portable AI Dev Kit

Portable AI Dev Kit is a Windows x64 desktop control center for carrying AI developer tools on a USB drive, external SSD, or portable work disk.

It is designed for developers who frequently switch computers and cannot rely on the host machine having Node.js, Git, Codex CLI, Pi Coding Agent, Antigravity CLI, or freebuff preinstalled.

[中文说明](README.zh-CN.md)

![Portable AI Dev Kit screenshot](docs/screenshot.png)

## Key Capabilities

- `Tauri v2 + React + TypeScript` desktop GUI with English / Chinese localization and Global / China Mirror network modes.
- Initializes a self-contained portable workspace under the drive root, managing portable runtimes (`Node.js`, `Git`), preset AI CLIs, a tool marketplace, and custom tools.
- **High-Speed Updates on Slow Removable Drives**:
  - Checks remote vs. installed versions before updating to short-circuit already up-to-date healthy installs.
  - Stages and verifies all installs/updates on the host SSD first before touching the portable volume.
  - Uses incremental diff-sync with minimal diff-backups for cross-volume updates, skipping unchanged files and rolling back cleanly on failure or cancellation.
  - Automatically switches high-file-count npm tools (e.g., Pi Coding Agent with 16,000+ small files) to **Portable Bundle Mode** (`portable-bundle.tar.gz` + `portable-bundle.json` on the drive + automatic host SSD run-cache hydration on any machine), cutting multi-minute USB small-file writes down to seconds.
- **Launch Isolation & Reliable Updates**:
  - Redirects `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, and `XDG_*` into the portable `state/` directory without modifying system PATH or requiring admin rights.
  - Suppresses disruptive self-update/background-update loops during tool launch (`AGY_CLI_DISABLE_AUTO_UPDATE=1` for Antigravity, `PORTABLE_AI_DISABLE_AUTO_UPDATE=1` + local SSD binary cache patch for `freebuff`/`codebuff`) while keeping explicit updates via the GUI or CLI working reliably.
- **Live Runtime Health Checks**: Reports root writability, drive free space, portable Node/npm readiness, host SSD run-cache usage, stale update backups, missing npm entrypoints, and on-demand drive write speed.

## Portable Semantics

The app distinguishes between:

- **Portable installed**: the tool (or its portable bundle) exists inside this kit and moves with the drive.
- **Host available**: the tool exists on the current machine's global PATH, but cannot be relied upon on another computer.

Host detection is informational only. Only tools installed into the current drive by this kit are considered portable-ready.

## Requirements

- Windows x64 (uses built-in `tar.exe`, `robocopy.exe`, and WebView2).
- Internet access for initial runtime and AI CLI installation/updates.
- No administrator permissions required for normal use.

## Quick Start

From the source directory, always build release executables with **`npm run tauri:build`** (so Tauri enables `custom-protocol` and embeds `dist/`; do not deploy a bare `cargo build --release` binary):

```powershell
npm install --cache .\cache\npm --registry https://registry.npmjs.org/
npm run tauri:build
.\src-tauri\target\release\portable-ai-dev-kit.exe
```

For mainland China networks:

```powershell
npm install --cache .\cache\npm --registry https://registry.npmmirror.com/
```

Once deployed to the portable drive root, launch `portable-ai-dev-kit.exe` directly or via `Start.cmd`.

## Headless CLI Commands

```powershell
.\portable-ai-dev-kit.exe --health-check
.\portable-ai-dev-kit.exe --export-diagnostics
.\portable-ai-dev-kit.exe --install-tool <tool-id>
.\portable-ai-dev-kit.exe --update-tool <tool-id>
```

## Development & Verification

```powershell
npm run tauri:dev
npm run verify
```

`npm run verify` runs frontend tests, TypeScript checks, Vite production build, `cargo fmt --check`, `cargo test --locked --lib`, and `cargo clippy --locked --lib -- -D warnings`.

## Directory Layout

```text
apps/       Portable runtimes (Node.js, Git)
cache/      Download cache, extraction staging, and npm cache
config/     Tool manifest (tool-manifest.json), marketplace.json, and settings
docs/       Documentation assets and screenshots
logs/       Launch logs and exported diagnostics reports
state/      Portable HOME, APPDATA, XDG state, launcher .bat files, and tool-state.json
tools/      Installed AI CLIs (or portable-bundle.tar.gz single-file bundles)
workspace/  Default working directory
```

Source-controlled tool definitions live in `config/tool-manifest.json` and `config/marketplace.json`. Runtime state, installed binaries, caches, and build outputs are git-ignored.
