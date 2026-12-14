# 便携 AI 开发套件

便携 AI 开发套件是一个面向 Windows x64 的桌面控制台，用于把 AI 开发工具放进 U 盘、移动硬盘或外置 SSD 中随身携带。

它的目标是解决频繁更换工作设备时没有开发环境的问题：即使目标电脑没有安装 Node.js、Git、Codex CLI、Pi Coding Agent、Antigravity CLI、freebuff 等工具，也可以通过移动盘里的集成环境安装、更新、卸载和运行它们。

[English](README.md)

![便携 AI 开发套件截图](docs/screenshot.png)

## 核心特性

- 提供 `Tauri v2 + React + TypeScript` 桌面 GUI，支持中英文切换与国内镜像 / 国际源切换。
- 在当前移动盘根目录初始化便携工作区，支持管理便携运行时（Node.js、Git）、预设 AI CLI、工具市场与自定义工具。
- **慢速移动盘高速更新架构**：
  - 更新前先比对本地与远端最新版本，一致且完整时直接短路跳过重复安装。
  - 所有安装/更新先在本机 SSD staging 目录完成并校验通过，再部署到移动盘。
  - 中小型工具跨盘更新采用增量差异同步与轻量差异备份，跳过未变化文件；失败或取消时精确回滚。
  - 文件数较多的大型 npm 工具（如含 16,000+ 小文件的 Pi Coding Agent）自动采用**单包归档 + 本机 SSD 运行缓存模式**：移动盘仅存储 `portable-bundle.tar.gz` + `portable-bundle.json` 两个文件（顺序写入数秒完成），启动时自动在本机 SSD 解压缓存运行，换电脑即插即用。
- **启动隔离与可靠更新**：
  - 启动工具时自动将 `HOME`、`USERPROFILE`、`APPDATA`、`LOCALAPPDATA`、`XDG_*` 重定向到移动盘 `state/` 目录，不污染宿主机 PATH，无需管理员权限。
  - 启动期统一隔离各工具自身的强制/后台自更新（如为 `agy.exe` 注入 `AGY_CLI_DISABLE_AUTO_UPDATE=1`，为 `freebuff`/`codebuff` 修补 `launcher.js` 注入 `PORTABLE_AI_DISABLE_AUTO_UPDATE=1` 与本机 SSD 二进制缓存），避免陷入启动更新死循环；通过控制台“更新”或显式命令行指令仍可正常更新。
- **实时运行时健康检查**：实时监控根目录可写性、移动盘可用空间、便携 Node/npm 状态、本机 SSD 运行缓存、残留更新备份、工具残缺入口及写入速度（手动刷新触发）。

## 便携语义

应用严格区分两种状态：

- **已安装到移动盘**：工具（或其单包归档）存在于套件目录内，可以跟随移动盘迁移到其他电脑。
- **仅宿主机可用**：工具仅存在于当前电脑的全局环境中，换电脑后不可依赖。

宿主机检测仅作为参考提示。只有通过本套件安装到当前移动盘的工具，才会被视为真正的便携就绪状态。

## 运行要求

- Windows x64（内置系统 `tar.exe`、`robocopy.exe` 与 WebView2）。
- 首次安装运行时和 AI CLI 需要联网。
- 正常使用不需要管理员权限。

## 快速开始

在源码目录中构建发布版（**务必使用 `npm run tauri:build`** 以启用 `custom-protocol` 内嵌前端资源，不要直接裸跑 `cargo build --release`）：

```powershell
npm install --cache .\cache\npm --registry https://registry.npmjs.org/
npm run tauri:build
.\src-tauri\target\release\portable-ai-dev-kit.exe
```

如果国内网络访问 npm 官方源较慢，可使用国内镜像：

```powershell
npm install --cache .\cache\npm --registry https://registry.npmmirror.com/
```

部署到移动盘根目录后，直接双击 `portable-ai-dev-kit.exe` 或运行 `Start.cmd` 即可。

## 无头命令行模式

编译后的 `portable-ai-dev-kit.exe` 也支持直接命令行调用：

```powershell
.\portable-ai-dev-kit.exe --health-check
.\portable-ai-dev-kit.exe --export-diagnostics
.\portable-ai-dev-kit.exe --install-tool <tool-id>
.\portable-ai-dev-kit.exe --update-tool <tool-id>
```

## 开发与验证

```powershell
npm run tauri:dev
npm run verify
```

`npm run verify` 会依次执行前端单测、TypeScript 编译、Vite 打包、`cargo fmt --check`、`cargo test --locked --lib` 与 `cargo clippy --locked --lib -- -D warnings`。

## 目录结构

```text
apps/       Node.js、Git 等便携运行时
cache/      下载缓存、解压临时目录与 npm 缓存
config/     工具清单（tool-manifest.json）、市场（marketplace.json）与设置
docs/       项目截图等文档资源
logs/       启动日志与诊断报告
state/      便携 HOME、APPDATA、XDG 状态、启动批处理与 tool-state.json
tools/      AI CLI 安装目录（或单包归档 portable-bundle.tar.gz）
workspace/  默认工作目录
```

源码中预设工具配置位于 `config/tool-manifest.json` 和 `config/marketplace.json`。本地运行时、已安装工具、缓存和构建产物均已由 `.gitignore` 忽略。
