# 会话交接 — OpenCode Bun 便携盘崩溃修复

**项目**: Portable AI Dev Kit (Tauri + React + Rust)
**最后会话日期**: 2026-07-11
**构建目录**: `D:\BXAI_temp_build`
**部署目录（F 盘）**: `F:\BXAI`

---

## 如何接续

在 Windows 环境新会话中直接说：

> 读 HANDOFF.md 继续修复 OpenCode 的 Bun sentinel mismatch 问题

我会读本文件恢复完整上下文。

---

## 🔴 核心问题

### 问题描述
OpenCode（opencode-ai 包）是 Bun 打包的独立二进制。当从 F 盘（USB/便携盘）直接加载 `opencode.exe` 时，Bun 引擎崩溃：

```
panic(main thread): sentinel mismatch: expected 0, found 42
oh no: Bun has crashed. This indicates a bug in Bun, not your code.
```

这是 Bun 引擎的**已知限制**（issue #15982），不是代码问题。

### 当前状态（WSL 环境，无法编译 Windows .exe）

1. **代码已全部修改完毕** — `src-tauri/src/portable.rs` 包含所有修复
2. **但无法构建 Windows 可执行文件** — 当前是 WSL/Linux 环境，`cargo clean` 后只剩 `x86_64-unknown-linux-gnu` target，没有 Windows 交叉编译工具链
3. **用户之前部署的 .exe（09:40 构建的 9.6MB）不包含最新修复** — 需要在本机 Windows 上重新编译

---

## 📋 已做代码修改（4 处，均在 `src-tauri/src/portable.rs`）

### 修改 1：安装后验证的 Bun 崩溃检测 + 自动本地运行缓存
**大约第 1070-1220 行，`install_npm_tool` 函数**

- `looks_like_bun_portable_crash()` → 检查 stderr 包含 "sentinel mismatch" / "bun has crashed" / "panic(main thread)" + "bun"
- `promote_local_run_cache()` → 检测到 Bun 崩溃后，自动复制到 `%LOCALAPPDATA%\Portable-AI-Dev-Kit\run-cache\{tool_id}`
- `register_local_run_tool()` → 在 `state/local-run-tools.json` 中注册
- `verify_tool_at_root()` → 在缓存路径上验证可执行
- `persist_custom_tool_definition()` → 更新工具定义为正确的 bin 路径（`opencode.cmd` 而非 `opencode-ai.cmd`）

### 修改 2：紧急缓存备选（last-resort direct cache copy）
**`install_npm_tool` 函数，`local_run_note.is_none()` 块之前**

当正式的 `promote_local_run_cache` 流程失败后、回滚之前，检查 staging 目录是否还存在。如果存在且是 Bun 崩溃，直接复制 staging 到本地 SSD 缓存，验证通过后注册。

### 修改 3：回滚容错（file lock 处理）
**`rollback_npm_install` 函数**

- 使用 `let _ = remove_dir_all_retry(&destination)` 忽略文件锁错误
- 回滚失败时不终止，改为中文提示"文件可能被其他进程锁定"
- 新版保留在便携盘上不影响缓存运行

### 修改 4：新增版本读取辅助函数
**`portable_npm_package_version_from_path()` 函数**

从任意路径（staging、缓存等）读取 npm 包版本，不限于便携盘路径。

---

## 🏗️ 在 Windows 上构建

### 前置条件

在 Windows 上需要安装：
1. **Rust** → https://rustup.rs
2. **Node.js**（用于前端构建）
3. **Visual Studio Build Tools**（含 Windows SDK，编译 Tauri 需要）

> Tauri v2 的 Windows 构建依赖 WebView2（Win10+ 自带）和 `cargo tauri build` 或直接 `cargo build --release`

### 构建步骤

```powershell
# 1. 进入项目目录
cd D:\BXAI_temp_build

# 2. 安装前端依赖（如果尚未安装）
npm install

# 3. 构建前端
apps\node\node.exe ./node_modules/typescript/bin/tsc
apps\node\node.exe ./node_modules/vite/bin/vite.js build

# 4. 编译 Rust 后端（Windows 可执行文件）
cd src-tauri
cargo build --release

# 5. 部署到 F 盘
copy target\release\portable-ai-dev-kit.exe F:\BXAI\
```

### 验证编译

```powershell
cargo check
cargo test --lib
```

---

## 🛠️ 手动修复 PowerShell 脚本（备选方案）

**如果更新流程仍然失败**，在 Windows 上运行以下脚本手动创建本地运行缓存：

```powershell
# save as: fix-opencode-cache.ps1
# 在 Windows PowerShell 中以管理员身份运行：
# powershell -ExecutionPolicy Bypass -File fix-opencode-cache.ps1

param(
    [string]$KitRoot = "F:\BXAI"
)

$ErrorActionPreference = "Continue"
$toolId = "custom-opencode"
$toolName = "OpenCode"
$packageName = "opencode-ai"
$binName = "opencode"

$portablePath = Join-Path $KitRoot "tools\custom\custom-opencode"
$cacheRoot = Join-Path $env:LOCALAPPDATA "Portable-AI-Dev-Kit\run-cache"
$cachePath = Join-Path $cacheRoot $toolId
$registryPath = Join-Path $KitRoot "state\local-run-tools.json"

Write-Host "=== Portable AI Dev Kit - Local Run Cache Repair ===" -ForegroundColor Cyan
Write-Host "Target: $toolName ($toolId)" -ForegroundColor Cyan
Write-Host "Portable: $portablePath" -ForegroundColor Gray
Write-Host "Cache:    $cachePath" -ForegroundColor Gray
Write-Host ""

# Check portable install exists
if (-not (Test-Path $portablePath)) {
    Write-Error "Portable install not found at $portablePath"
    exit 1
}

# Create cache directory
if (Test-Path $cachePath) {
    Write-Host "Removing old cache..." -ForegroundColor Yellow
    Remove-Item -Recurse -Force $cachePath -ErrorAction SilentlyContinue
}
New-Item -ItemType Directory -Path $cachePath -Force -ErrorAction Stop | Out-Null
Write-Host "Created cache directory" -ForegroundColor Green

# Copy tool tree
Write-Host "Copying OpenCode to local SSD cache (this may take a moment)..." -ForegroundColor Yellow
Copy-Item -Path "$portablePath\*" -Destination $cachePath -Recurse -Force -ErrorAction Stop
Write-Host "Copy complete" -ForegroundColor Green

# Write version stamp
$packageJsonPath = Join-Path $cachePath "node_modules\$packageName\package.json"
if (Test-Path $packageJsonPath) {
    try {
        $pkg = Get-Content $packageJsonPath -Raw | ConvertFrom-Json
        $version = $pkg.version
        Set-Content -Path (Join-Path $cachePath ".portable-run-stamp") -Value $version
        Write-Host "Version: $version" -ForegroundColor Green
    } catch {
        Set-Content -Path (Join-Path $cachePath ".portable-run-stamp") -Value "unknown"
    }
} else {
    Write-Warning "package.json not found at $packageJsonPath"
    Set-Content -Path (Join-Path $cachePath ".portable-run-stamp") -Value "unknown"
}

# Create/update local-run-tools.json
Write-Host "Updating local-run registry..." -ForegroundColor Yellow
$registryDir = Split-Path $registryPath -Parent
if (-not (Test-Path $registryDir)) {
    New-Item -ItemType Directory -Path $registryDir -Force | Out-Null
}

$registry = @{}
if (Test-Path $registryPath) {
    try {
        $content = Get-Content $registryPath -Raw
        $registry = $content | ConvertFrom-Json
    } catch {
        Write-Warning "Failed to parse existing registry, creating new"
    }
}
if (-not $registry.tools) {
    $registry = @{ tools = @{} }
}
$registry.tools.$toolId = @{ sourceVersion = "unknown" }
$registry | ConvertTo-Json -Depth 10 | Set-Content $registryPath -Force
Write-Host "Registry updated at $registryPath" -ForegroundColor Green

# Verify cache - check that the .cmd entry point exists
$opencodeCmd = Join-Path $cachePath "node_modules\.bin\$binName.cmd"
if (Test-Path $opencodeCmd) {
    Write-Host ""
    Write-Host "=== SUCCESS ===" -ForegroundColor Green
    Write-Host "Local run cache is ready!" -ForegroundColor Green
    Write-Host "Entry point: $opencodeCmd" -ForegroundColor Green
    Write-Host ""
    Write-Host "Now restart the Portable AI Dev Kit app and launch OpenCode." -ForegroundColor Cyan
    Write-Host "It should run from the local SSD cache instead of the portable drive." -ForegroundColor Cyan
} else {
    Write-Warning "Expected entry point not found at $opencodeCmd"
    $found = Get-ChildItem -Path (Join-Path $cachePath "node_modules\.bin") -Filter "*.cmd" | Select-Object -First 1
    if ($found) {
        Write-Host "Found alternative entry: $($found.FullName)" -ForegroundColor Yellow
        Write-Host "You may need to update the tool definition in custom-tools.json to use this path." -ForegroundColor Yellow
    }
}
```

---

## 📁 相关文件

| 文件 | 说明 |
|------|------|
| `src-tauri/src/portable.rs` | **所有修改都在这里** — local-run cache、Bun crash 检测、回滚容错 |
| `src-tauri/src/lib.rs` | Tauri IPC 命令绑定（新增 `timeout_secs` 参数） |
| `config/marketplace.json` | OpenCode 市场定义（`opencode-ai@latest`） |
| `config/tool-manifest.json` | 内置工具清单（Codex、Claude 等） |
| `state/local-run-tools.json` | **运行时创建** — 本地运行缓存注册表 |

---

## 🔍 下次需要确认的事项

1. **在 Windows 上 `cargo build --release` 编译** — 得到包含所有修复的 `.exe`
2. **部署到 F:\BXAI\**
3. **在 UI 中对 OpenCode 点"更新"** — 验证新流程：
   - npm install → staging → 部署到 F 盘 → Bun 崩溃检测 → 自动创建本地缓存 → 成功
4. **如果更新仍然失败** — 运行上面的 PowerShell 脚本手动创建缓存
5. **检查 custom-tools.json** — 确保 OpenCode 的 bin 路径已更新为 `opencode.cmd`（而非 `opencode-ai.cmd`）
