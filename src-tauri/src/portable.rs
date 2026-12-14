use crate::operations;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex},
};
use thiserror::Error;
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

static STATE_LOCK: Mutex<()> = Mutex::new(());
static ACTION_LOCK: Mutex<()> = Mutex::new(());
static BOOTSTRAPPED_ROOTS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
type HostPathCacheEntry = (std::time::Instant, Option<String>);
static HOST_PATH_CACHE: LazyLock<Mutex<Option<HostPathCacheEntry>>> =
    LazyLock::new(|| Mutex::new(None));

const HOST_PATH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);
const DIFF_BACKUP_MARKER: &str = ".portable-diff-backup";
const DIFF_BACKUP_ADDED_FILE: &str = ".portable-added-files";
const PORTABLE_BUNDLE_ARCHIVE: &str = "portable-bundle.tar.gz";
const PORTABLE_BUNDLE_META: &str = "portable-bundle.json";
const BUNDLE_FILE_THRESHOLD: usize = 80;

const MAX_COMMAND_OUTPUT_BYTES: usize = 1024 * 1024;
const NPM_INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const DOWNLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3 * 60);
const EXPAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);
const SCRIPT_INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const POST_DEPLOY_VERIFY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MANIFEST_PATH: &str = "config/tool-manifest.json";
const SETTINGS_PATH: &str = "config/app-settings.json";
const STATE_PATH: &str = "state/tool-state.json";
const LOCAL_RUN_REGISTRY_PATH: &str = "state/local-run-tools.json";
const MARKETPLACE_PATH: &str = "config/marketplace.json";
const DEFAULT_MARKETPLACE_JSON: &str = include_str!("../../config/marketplace.json");

#[derive(Debug, Error)]
pub enum AppError {
    #[error("{0}")]
    Message(String),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl serde::Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

#[derive(Clone, Debug)]
pub struct AppState {
    pub root: PathBuf,
}

impl AppState {
    pub fn discover() -> Result<Self, AppError> {
        if let Ok(root) = env::var("PORTABLE_AI_KIT_ROOT") {
            return Ok(Self {
                root: normalize_path(PathBuf::from(root))?,
            });
        }

        let candidates: Vec<PathBuf> = [
            env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf)),
            env::current_dir().ok(),
        ]
        .into_iter()
        .flatten()
        .collect();

        for candidate in &candidates {
            if let Some(root) = find_manifest_root(candidate) {
                return Ok(Self {
                    root: normalize_path(root)?,
                });
            }
        }

        if let Some(first) = candidates.into_iter().next() {
            return Ok(Self {
                root: normalize_path(first)?,
            });
        }

        Err(AppError::Message(
            "无法定位便携根目录：未能读取可执行文件路径或当前目录".to_string(),
        ))
    }

    pub fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative.replace('/', "\\"))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub schema_version: u16,
    pub network_modes: BTreeMap<String, NetworkMode>,
    pub tools: Vec<ToolDefinition>,
}

#[derive(Debug, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CustomToolsFile {
    pub tools: Vec<ToolDefinition>,
}

#[derive(Debug, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceFile {
    pub tools: Vec<MarketplaceDefinition>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    pub package_name: String,
    pub category: String,
    pub homepage: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkMode {
    pub npm_registry: String,
    pub archive_source: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub id: String,
    pub name: String,
    pub kind: ToolKind,
    pub required: bool,
    pub base_path: String,
    pub package_name: Option<String>,
    #[serde(default)]
    pub version_command: Vec<String>,
    #[serde(default)]
    pub host_version_command: Vec<String>,
    #[serde(default)]
    pub bin_paths: Vec<String>,
    #[serde(default)]
    pub run_command: Vec<String>,
    #[serde(default)]
    pub login_command: Vec<String>,
    pub install: InstallDefinition,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ToolKind {
    Runtime,
    AiCli,
    App,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct InstallDefinition {
    #[serde(rename = "type")]
    pub install_type: InstallType,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub archive_name: Option<String>,
    pub installer_type: Option<String>,
    #[serde(default)]
    pub urls: BTreeMap<String, String>,
    pub script_url: Option<String>,
    #[serde(default)]
    pub script_args: Vec<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum InstallType {
    Npm,
    Archive,
    PowershellScript,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub network_mode: String,
    pub workspace_path: String,
    pub auto_open_workspace: bool,
    #[serde(default = "default_install_timeout")]
    pub install_timeout: u64,
}

fn default_install_timeout() -> u64 {
    600
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            network_mode: "global".to_string(),
            workspace_path: "workspace".to_string(),
            auto_open_workspace: false,
            install_timeout: default_install_timeout(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ToolStateFile {
    #[serde(default)]
    pub tools: BTreeMap<String, PersistedToolState>,
}

#[derive(Debug, Deserialize, Serialize, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PersistedToolState {
    pub installed_version: Option<String>,
    pub host_version: Option<String>,
    pub wanted_version: Option<String>,
    pub source: Option<String>,
    pub installed_at: Option<String>,
    pub updated_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Dashboard {
    pub root: String,
    pub workspace: String,
    pub workspace_path: String,
    pub network_mode: String,
    pub auto_open_workspace: bool,
    pub install_timeout: u64,
    pub tools: Vec<ToolView>,
    pub health: HealthReport,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolView {
    pub id: String,
    pub name: String,
    pub kind: ToolKind,
    pub required: bool,
    pub status: ToolStatus,
    pub installed_version: Option<String>,
    pub wanted_version: Option<String>,
    pub install_source: String,
    pub base_path: String,
    pub launch_path: Option<String>,
    pub host_available: bool,
    pub host_version: Option<String>,
    pub local_run_cache: bool,
    pub last_error: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ToolStatus {
    Ready,
    Missing,
    Partial,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthReport {
    pub summary: HealthSummary,
    pub checks: Vec<HealthCheck>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum HealthSummary {
    Healthy,
    Warning,
    Unhealthy,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheck {
    pub id: String,
    pub label: String,
    pub status: CheckStatus,
    pub message: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CheckStatus {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCommandResult {
    pub tool_id: String,
    pub action: String,
    pub success: bool,
    pub message: String,
    pub output: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsReport {
    pub path: String,
}

pub struct ToolActionRequest {
    tool_id: String,
    action: String,
    timeout_secs: Option<u64>,
}

impl ToolActionRequest {
    pub fn new(tool_id: String, action: &str) -> Self {
        Self {
            tool_id,
            action: action.to_string(),
            timeout_secs: None,
        }
    }

    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = Some(secs);
        self
    }
}

pub fn bootstrap_kit(app: &AppState) -> Result<(), AppError> {
    // Skip the 14 create_dir_all + state-file check if we've already
    // bootstrapped this root in the current process. Dashboard refresh
    // triggers bootstrap_kit every call, which is visibly slow on network
    // drives.
    {
        let cache = BOOTSTRAPPED_ROOTS.lock().unwrap_or_else(|p| p.into_inner());
        if cache.contains(&app.root) {
            return Ok(());
        }
    }

    for relative in [
        "apps",
        "cache",
        "cache/downloads",
        "config",
        "logs",
        "scripts",
        "state",
        "state/home",
        "state/appdata",
        "state/localappdata",
        "state/xdg/config",
        "state/xdg/cache",
        "state/xdg/state",
        "tools",
        "workspace",
    ] {
        fs::create_dir_all(app.path(relative))?;
    }

    if !app.path(STATE_PATH).exists() {
        update_state(app, |_| {})?;
    }

    BOOTSTRAPPED_ROOTS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(app.root.clone());

    Ok(())
}

pub fn get_dashboard(app: &AppState, force: bool) -> Result<Dashboard, AppError> {
    bootstrap_kit(app)?;
    let manifest = load_manifest(app)?;
    let settings = load_settings(app)?;
    let original = load_state(app)?;
    let mut state = original.clone();
    let tools = manifest
        .tools
        .iter()
        .map(|tool| tool_view(app, tool, &mut state, force))
        .collect::<Result<Vec<_>, _>>()?;
    let health = check_health_with_tools(app, &manifest, &settings, &tools, force)?;
    save_probe_state(app, &original, &state)?;

    Ok(Dashboard {
        root: display_path(&app.root),
        workspace: display_path(&app.path(&settings.workspace_path)),
        workspace_path: settings.workspace_path,
        network_mode: settings.network_mode,
        auto_open_workspace: settings.auto_open_workspace,
        install_timeout: settings.install_timeout,
        tools,
        health,
    })
}

pub fn check_health(app: &AppState) -> Result<HealthReport, AppError> {
    Ok(get_dashboard(app, true)?.health)
}

pub fn export_diagnostics(app: &AppState) -> Result<DiagnosticsReport, AppError> {
    bootstrap_kit(app)?;
    let dashboard = get_dashboard(app, false)?;
    let marketplace = load_marketplace(app).unwrap_or_default();
    let report = render_diagnostics_report(&dashboard, &marketplace);
    let logs_dir = app.path("logs");
    fs::create_dir_all(&logs_dir)?;
    let timestamp = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "unknown-time".to_string())
        .replace(':', "-");
    let path = logs_dir.join(format!("diagnostics_{}.md", timestamp));
    fs::write(&path, report)?;
    Ok(DiagnosticsReport {
        path: display_path(&path),
    })
}

fn check_health_with_tools(
    app: &AppState,
    manifest: &Manifest,
    _settings: &Settings,
    tools: &[ToolView],
    force: bool,
) -> Result<HealthReport, AppError> {
    let mut checks = Vec::new();

    if let Ok(metadata) = fs::metadata(&app.root) {
        checks.push(HealthCheck {
            id: "root-writable".to_string(),
            label: "根目录写入权限".to_string(),
            status: if metadata.permissions().readonly() {
                CheckStatus::Error
            } else {
                CheckStatus::Ok
            },
            message: if metadata.permissions().readonly() {
                "根目录为只读，无法写入状态或安装工具".to_string()
            } else {
                "可正常读写".to_string()
            },
        });
    }

    if let Some(space_check) = probe_disk_space(app) {
        checks.push(space_check);
    }

    if let Some(npm_check) = portable_npm_health_check(app, tools.iter().find(|t| t.id == "node")) {
        checks.push(npm_check);
    }

    // Write-speed probe (only on force refresh, not every load).
    if let Some(speed_check) = probe_write_speed(app, force) {
        checks.push(speed_check);
    }

    if let Err(error) = validate_marketplace_file(app) {
        checks.push(HealthCheck {
            id: "marketplace-config".to_string(),
            label: "工具市场配置".to_string(),
            status: CheckStatus::Warning,
            message: error.to_string(),
        });
    }

    if let Some(backup_check) = stale_backup_health_check(app) {
        checks.push(backup_check);
    }

    if let Some(cache_check) = local_run_cache_health_check(app, tools) {
        checks.push(cache_check);
    }

    for tool in &manifest.tools {
        let Some(view) = tools.iter().find(|view| view.id == tool.id) else {
            continue;
        };
        if tool.required && view.status != ToolStatus::Ready {
            let portability_note = if view.host_available {
                "；宿主机已检测到，但尚未安装到当前移动盘"
            } else {
                ""
            };
            checks.push(HealthCheck {
                id: format!("tool-{}", tool.id),
                label: format!("{} 状态", tool.name),
                status: CheckStatus::Warning,
                message: format!(
                    "{}：{}{}",
                    tool.name,
                    status_label(&view.status),
                    portability_note
                ),
            });
        } else if !tool.required && view.status == ToolStatus::Partial {
            let detail = view
                .last_error
                .as_deref()
                .filter(|msg| !msg.trim().is_empty())
                .unwrap_or("安装不完整，建议重新安装或更新修复");
            checks.push(HealthCheck {
                id: format!("tool-{}", tool.id),
                label: format!("{} 状态", tool.name),
                status: CheckStatus::Warning,
                message: detail.to_string(),
            });
        }
    }

    let summary = summarize_checks(&checks);
    Ok(HealthReport { summary, checks })
}

pub fn tool_action(
    app: &AppState,
    request: ToolActionRequest,
) -> Result<ToolCommandResult, AppError> {
    let _action_guard = ACTION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    bootstrap_kit(app)?;
    let manifest = load_manifest(app)?;
    let settings = load_settings(app)?;
    let tool = find_tool(&manifest, &request.tool_id)?;

    let timeout = marketplace_install_timeout(Some(
        request.timeout_secs.unwrap_or(settings.install_timeout),
    ));
    match request.action.as_str() {
        "install" => install_tool(app, &manifest, &settings, tool, timeout, false),
        "update" => install_tool(app, &manifest, &settings, tool, timeout, true),
        "uninstall" => uninstall_tool(app, tool),
        _ => Err(AppError::Message(format!(
            "未知工具操作：{}",
            request.action
        ))),
    }
}

pub fn run_tool(
    app: &AppState,
    tool_id: &str,
    workspace_dir: Option<String>,
) -> Result<ToolCommandResult, AppError> {
    bootstrap_kit(app)?;
    let manifest = load_manifest(app)?;
    let tool = find_tool(&manifest, tool_id)?;
    let command = if tool.run_command.is_empty() {
        tool.bin_paths.clone()
    } else {
        tool.run_command.clone()
    };
    if command.is_empty() {
        return Err(AppError::Message(format!("{} 未定义运行命令", tool.name)));
    }

    let output = spawn_terminal_command(app, tool, &command, "运行", workspace_dir)?;

    Ok(ToolCommandResult {
        tool_id: tool.id.clone(),
        action: "launch".to_string(),
        success: true,
        message: format!("已在新终端中启动 {}", tool.name),
        output,
    })
}

pub fn login_tool(
    app: &AppState,
    tool_id: &str,
    workspace_dir: Option<String>,
) -> Result<ToolCommandResult, AppError> {
    bootstrap_kit(app)?;
    let manifest = load_manifest(app)?;
    let tool = find_tool(&manifest, tool_id)?;
    let command = if tool.login_command.is_empty() {
        tool.run_command.clone()
    } else {
        tool.login_command.clone()
    };
    if command.is_empty() {
        return Err(AppError::Message(format!("{} 未定义登录命令", tool.name)));
    }

    let output = spawn_terminal_command(app, tool, &command, "登录", workspace_dir)?;

    Ok(ToolCommandResult {
        tool_id: tool.id.clone(),
        action: "login".to_string(),
        success: true,
        message: format!("已在新终端中打开 {} 登录流程", tool.name),
        output,
    })
}

fn spawn_terminal_command(
    app: &AppState,
    tool: &ToolDefinition,
    command: &[String],
    purpose: &str,
    workspace_dir: Option<String>,
) -> Result<String, AppError> {
    let use_local_run = is_local_run_tool_def(app, tool);
    let mut cache_note = String::new();
    if use_local_run {
        let cache_path = host_run_cache_dir(&tool.id);
        let entry_point = tool
            .bin_paths
            .first()
            .map(|rel| cache_path.join(rel.replace('/', "\\")));
        let cache_cold = !cache_path.exists() || entry_point.is_none_or(|p| !p.is_file());
        if cache_cold {
            cache_note = format!(
                "正在复制 {} 到本机 SSD 运行缓存（首次使用或版本更新），请稍候...\r\n",
                tool.name
            );
        }
        ensure_local_run_cache(app, tool)?;
    }
    let exe = resolve_tool_relative(app, tool, &command[0]);
    if !exe.exists() {
        return Err(AppError::Message(format!("{} 尚未安装", tool.name)));
    }

    let args = command
        .iter()
        .skip(1)
        .map(|arg| quote_cmd_arg(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let workspace = workspace_dir
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| app.path("workspace"));
    fs::create_dir_all(&workspace)?;
    let workspace_str = display_path(&workspace);

    // Path of the tool executable relative to the kit root, so the .bat
    // resolves it from %KIT_ROOT% rather than a hard-coded drive letter.
    // Local-run tools (Bun standalones) live under host LOCALAPPDATA instead.
    let exe_rel_to_root = exe
        .strip_prefix(&app.root)
        .ok()
        .map(|p| p.display().to_string());
    let exe_absolute = display_path(&exe);
    let host_temp = display_path(&env::temp_dir());

    // Create the batch file launcher in state directory
    let bat_name = format!("run_{}.bat", tool.id);
    let bat_path = app.path("state").join(&bat_name);

    // Generate batch file content.
    //
    // %~dp0 expands to the directory of this .bat ("<KIT_ROOT>\state\"),
    // so "%~dp0.." is the kit root regardless of which drive the kit is
    // currently mounted on. This keeps the launcher correct when the
    // portable disk is plugged into a different machine with a new drive
    // letter (or when the user manually double-clicks a stale .bat).
    //
    // For Bun/OpenCode local-run mode we still redirect HOME/APPDATA into the
    // portable kit, but TEMP/TMP and the executable itself stay on the host
    // SSD — Bun panics when the standalone .exe is loaded from some USB volumes.
    let (temp_lines, run_line) = if use_local_run || exe_rel_to_root.is_none() {
        (
            format!(
                "set \"TEMP={host_temp}\"\r\n\
                 set \"TMP={host_temp}\"\r\n\
                 if not exist \"%TEMP%\" mkdir \"%TEMP%\" >nul 2>nul\r\n"
            ),
            format!("\"{exe}\" {args}\r\n", exe = exe_absolute, args = args),
        )
    } else {
        (
            "set \"TEMP=%KIT_ROOT%\\state\\temp\"\r\n\
             set \"TMP=%KIT_ROOT%\\state\\temp\"\r\n\
             if not exist \"%TEMP%\" mkdir \"%TEMP%\" >nul 2>nul\r\n"
                .to_string(),
            format!(
                "\"%KIT_ROOT%\\{exe_rel}\" {args}\r\n",
                exe_rel = exe_rel_to_root.ok_or_else(|| {
                    AppError::Message(format!("无法解析 {} 的便携启动路径", tool.name))
                })?,
                args = args
            ),
        )
    };
    // Ensure freebuff/codebuff launcher patches are applied even for pre-existing
    // installs so launching never traps the user in a forced-update loop.
    if let Some(pkg) = freebuff_family_package(tool) {
        let tool_root = resolve_tool_root(app, tool);
        let _ = patch_freebuff_launcher_at_root(&tool_root, pkg);
    }

    let extra_env_lines = if freebuff_family_package(tool).is_some() {
        let bin_cache = display_path(&host_run_cache_dir(&format!("{}-bin", tool.id)));
        format!(
            "set \"AGY_CLI_DISABLE_AUTO_UPDATE=1\"\r\n\
             set \"PORTABLE_AI_DISABLE_AUTO_UPDATE=1\"\r\n\
             set \"PORTABLE_AI_BIN_CACHE_DIR={bin_cache}\"\r\n"
        )
    } else {
        "set \"AGY_CLI_DISABLE_AUTO_UPDATE=1\"\r\n\
         set \"PORTABLE_AI_DISABLE_AUTO_UPDATE=1\"\r\n"
            .to_string()
    };

    let bat_content = format!(
        "@echo off\r\n\
         chcp 65001 >nul\r\n\
         setlocal\r\n\
         pushd \"%~dp0..\" >nul\r\n\
         set \"KIT_ROOT=%CD%\"\r\n\
         popd >nul\r\n\
         set \"HOME=%KIT_ROOT%\\state\\home\"\r\n\
         set \"USERPROFILE=%KIT_ROOT%\\state\\home\"\r\n\
         set \"APPDATA=%KIT_ROOT%\\state\\appdata\"\r\n\
         set \"LOCALAPPDATA=%KIT_ROOT%\\state\\localappdata\"\r\n\
         set \"XDG_CONFIG_HOME=%KIT_ROOT%\\state\\xdg\\config\"\r\n\
         set \"XDG_CACHE_HOME=%KIT_ROOT%\\state\\xdg\\cache\"\r\n\
         set \"XDG_STATE_HOME=%KIT_ROOT%\\state\\xdg\\state\"\r\n\
         set \"XDG_DATA_HOME=%KIT_ROOT%\\state\\xdg\\data\"\r\n\
         {temp_lines}\
         set \"GIT_CONFIG_NOSYSTEM=1\"\r\n\
         set \"NPM_CONFIG_CACHE=%KIT_ROOT%\\cache\\npm\"\r\n\
         set \"NPM_CONFIG_PREFIX=%KIT_ROOT%\\apps\\node\"\r\n\
         if not exist \"%NPM_CONFIG_CACHE%\" mkdir \"%NPM_CONFIG_CACHE%\" >nul 2>nul\r\n\
         {extra_env_lines}\
         set \"PATH=%KIT_ROOT%\\apps\\node;%KIT_ROOT%\\apps\\git\\cmd;%KIT_ROOT%\\apps\\git\\bin;%KIT_ROOT%\\apps\\git\\mingw64\\bin;%PATH%\"\r\n\
         cd /d \"{workspace}\"\r\n\
         {run_line}\
         endlocal\r\n",
        temp_lines = temp_lines,
        extra_env_lines = extra_env_lines,
        workspace = workspace_str,
        run_line = run_line
    );

    // Write batch file atomically. fs::rename on Windows uses
    // MOVEFILE_REPLACE_EXISTING, so we replace the live .bat in one syscall
    // rather than exists/remove/rename (which has a TOCTOU window).
    let bat_tmp = app.path("state").join(format!("{}.tmp", &bat_name));
    fs::write(&bat_tmp, &bat_content)?;
    fs::rename(&bat_tmp, &bat_path)?;

    let exe_str = display_path(&exe);
    let log_name = format!("{}_{}.log", action_log_prefix(purpose), tool.id);
    let log_path = app.path("logs").join(log_name);
    let command_line = format!("\"{}\" {}", exe_str, args).trim().to_string();
    let launch_details_base = format!(
        "工具: {tool_name}\r\n\
         动作: {purpose}\r\n\
         工作目录: {workspace}\r\n\
         可执行文件: {exe}\r\n\
         参数: {args}\r\n\
         命令行: {command_line}\r\n\
         批处理文件: {bat_path}\r\n\
         日志文件: {log_path}\r\n\r\n\
         --- run bat ---\r\n{bat_content}",
        tool_name = tool.name,
        purpose = purpose,
        workspace = workspace_str,
        exe = exe_str,
        args = args,
        command_line = command_line,
        bat_path = display_path(&bat_path),
        log_path = display_path(&log_path),
        bat_content = bat_content
    );
    let launch_details = if cache_note.is_empty() {
        launch_details_base
    } else {
        format!("{}{}", cache_note, launch_details_base)
    };
    fs::write(&log_path, &launch_details)?;

    let bat_path_str = display_path(&bat_path);
    let mut cmd = Command::new("cmd.exe");
    cmd.arg("/K").arg(&bat_path_str).current_dir(&workspace_str);
    apply_portable_env(app, &mut cmd);
    prepend_portable_paths(app, &mut cmd);

    // Detach child so its handle is not retained by us; we deliberately
    // do not wait — cmd.exe /K is interactive and should outlive this call.
    let child = cmd.spawn().map_err(|error| {
        AppError::Message(format!(
            "无法为 {} 打开 {} 终端：{}",
            tool.name, purpose, error
        ))
    })?;
    drop(child);
    Ok(launch_details)
}

fn install_tool(
    app: &AppState,
    manifest: &Manifest,
    settings: &Settings,
    tool: &ToolDefinition,
    timeout: std::time::Duration,
    is_update: bool,
) -> Result<ToolCommandResult, AppError> {
    operations::set_timeout(timeout);
    operations::check()?;
    let original = load_state(app)?;
    let mut state = original.clone();
    for dependency in &tool.install.depends_on {
        let dep = find_tool(manifest, dependency)?;
        let dep_view = tool_view(app, dep, &mut state, false)?;
        if dep_view.status != ToolStatus::Ready {
            let detail = dep_view
                .last_error
                .filter(|error| !error.trim().is_empty())
                .map(|error| format!("\n{}", error))
                .unwrap_or_default();
            return Err(AppError::Message(format!(
                "{} 依赖 {}，请先安装依赖项。{}",
                tool.name, dep.name, detail
            )));
        }
    }
    save_probe_state(app, &original, &state)?;

    let result = match tool.install.install_type {
        InstallType::Npm => install_npm_tool(app, settings, tool, timeout, is_update),
        InstallType::Archive => install_archive_tool(app, manifest, settings, tool, is_update),
        InstallType::PowershellScript => install_powershell_script_tool(app, tool, is_update),
    };
    if let Err(stopped) = operations::check() {
        let details = match result {
            Ok(result) => result.output,
            Err(error) => error.to_string(),
        };
        return Err(AppError::Message(format!("{}\n{}", stopped, details)));
    }
    result
}

fn install_npm_tool(
    app: &AppState,
    settings: &Settings,
    tool: &ToolDefinition,
    timeout: std::time::Duration,
    is_update: bool,
) -> Result<ToolCommandResult, AppError> {
    let package_name = tool
        .package_name
        .clone()
        .ok_or_else(|| AppError::Message(format!("{} 未配置 npm 包", tool.name)))?;
    let registry = resolve_registry(app, settings)?;

    // Fast path for updates: check the remote version first so an already-current
    // and healthy installation skips both npm install and slow USB disk I/O.
    let target_spec = if is_update {
        npm_update_spec(&package_name)
    } else {
        package_name.clone()
    };
    if is_update {
        if let (Some(installed), Some(remote)) = (
            portable_npm_package_version(app, tool),
            fetch_npm_target_version(app, &registry, &target_spec),
        ) {
            if installed == remote {
                let mut patch_note = None;
                if let Some(pkg) = freebuff_family_package(tool) {
                    patch_note = patch_freebuff_launcher_at_root(&app.path(&tool.base_path), pkg)?;
                }
                let verify_root = resolve_tool_root(app, tool);
                if verify_tool_at_root_with_options(
                    app,
                    tool,
                    &verify_root,
                    POST_DEPLOY_VERIFY_TIMEOUT,
                    false,
                    Some(&registry),
                )
                .is_ok()
                {
                    let mut output = format!(
                        "当前已安装版本 {} 与远端最新版本一致，已跳过重复安装。",
                        installed
                    );
                    if let Some(note) = patch_note {
                        output.push('\n');
                        output.push_str(&note);
                    }
                    persist_action_state(app, tool, true, Some(package_name), &output)?;
                    return Ok(ToolCommandResult {
                        tool_id: tool.id.clone(),
                        action: "update".to_string(),
                        success: true,
                        message: format!("{} 已是最新版本（{}）", tool.name, installed),
                        output,
                    });
                }
            }
        }
    }

    // Install on the local SSD first; the heavy npm I/O must not hit the
    // (possibly slow) portable drive. Updates reuse a warm SSD staging tree
    // so unchanged dependencies stay untouched on disk.
    let (staging, keep_warm) =
        install_npm_tool_to_staging(app, settings, tool, timeout, is_update)?;
    let cleanup_staging = |path: &Path| {
        if !keep_warm && path.exists() {
            let _ = remove_dir_all_retry(path);
        }
    };

    let mut combined = String::new();
    if let Some(pkg) = freebuff_family_package(tool) {
        if let Some(patch_note) = patch_freebuff_launcher_at_root(&staging, pkg)? {
            combined.push_str(&patch_note);
        }
    }

    // Resolve the actual executable from the package's npm `bin` metadata.
    // A package name is not necessarily a CLI command name: opencode-ai, for
    // example, exposes `opencode`. Validate it while the tree is still on the
    // local SSD so an invalid package never incurs a slow USB deployment.
    // For freebuff/codebuff, allow `ensureBinaryReady()` to sync the matching
    // release binary during install/update while keeping background auto-update off.
    let resolved_tool = match resolve_npm_tool_definition(&staging, tool).and_then(|resolved| {
        verify_tool_at_root_with_options(
            app,
            &resolved,
            &staging,
            timeout,
            false,
            Some(&registry),
        )?;
        Ok(resolved)
    }) {
        Ok(resolved) => resolved,
        Err(error) => {
            let _ = remove_dir_all_retry(&staging);
            return Err(error);
        }
    };

    // Cross-volume large npm trees (e.g. Pi with 16k+ tiny files): store a
    // single compressed archive (`portable-bundle.tar.gz` + metadata) on the
    // portable drive and execute from the host SSD run-cache. This replaces
    // 30-60 minutes of slow USB small-file random writes with a ~2-5s single
    // sequential file write while remaining 100% portable across computers.
    let destination = app.path(&resolved_tool.base_path);
    if !same_volume(&staging, &destination)
        && count_files_up_to(&staging, BUNDLE_FILE_THRESHOLD + 1) > BUNDLE_FILE_THRESHOLD
    {
        return deploy_npm_as_portable_bundle(
            app,
            &resolved_tool,
            &staging,
            keep_warm,
            &package_name,
            is_update,
            combined,
        );
    }

    // Move or incrementally sync the finished tree onto the portable drive,
    // with rollback. On failure the previous install is restored and we surface
    // an error. Cross-device deploys leave `staging` in place so Bun-crash
    // recovery can promote it into a host SSD run-cache without re-reading USB.
    if let Err(error) = swap_staged_install_into_place(app, tool, &staging) {
        cleanup_staging(&staging);
        // Preserve prior error semantics: persist a failure state and return
        // a ToolCommandResult so the UI shows the message.
        persist_action_state(
            app,
            tool,
            false,
            Some(package_name.clone()),
            &error.to_string(),
        )?;
        return Ok(ToolCommandResult {
            tool_id: tool.id.clone(),
            action: if is_update { "update" } else { "install" }.to_string(),
            success: false,
            message: format!("{} 安装失败", tool.name),
            output: error.to_string(),
        });
    }

    if let Some(pkg) = freebuff_family_package(&resolved_tool) {
        if combined.is_empty() {
            if let Some(patch_note) =
                patch_freebuff_launcher_at_root(&app.path(&resolved_tool.base_path), pkg)?
            {
                combined.push_str(&patch_note);
            }
        }
    }

    // The final probe is deliberately required rather than a best-effort
    // warmup. It prevents a copied-but-unlaunchable install from becoming a
    // green "installed" notification.
    //
    // OpenCode ships as a Bun standalone binary. Bun currently panics with
    // "sentinel mismatch" when the .exe lives on some portable/USB volumes,
    // even though the same tree runs fine from a local SSD (staging already
    // passed). In that case keep the portable copy for transport, promote the
    // leftover local staging tree into a host-side run-cache, and launch from
    // there.
    let mut final_probe = verify_installed_tool(app, &resolved_tool);
    if final_probe.is_err()
        && staging.exists()
        && !final_probe
            .as_ref()
            .err()
            .is_some_and(|error| looks_like_portable_binary_crash(&error.to_string()))
    {
        // A removable drive/antivirus can occasionally drop an individual JS
        // file. Retry from the verified local staging tree before reporting a
        // broken install.
        if replace_destination_from_staging(app, tool, &staging).is_ok() {
            final_probe = verify_installed_tool(app, &resolved_tool);
        }
    }

    let mut local_run_note = None;
    let mut prepared_cache = None;
    if let Err(error) = final_probe {
        let mut detail = error.to_string();
        let staging_still_present = staging.exists();
        if looks_like_portable_binary_crash(&detail) {
            match prepare_local_run_cache(
                app,
                &resolved_tool,
                staging_still_present.then_some(staging.as_path()),
            ) {
                Ok(cache_root) => {
                    match verify_tool_at_root(
                        app,
                        &resolved_tool,
                        &cache_root,
                        POST_DEPLOY_VERIFY_TIMEOUT,
                    ) {
                        Ok(_) => {
                            local_run_note = Some(format!(
                                "{} 在便携盘上无法直接运行（Bun 崩溃），已启用本机 SSD 运行缓存：{}",
                                resolved_tool.name,
                                display_path(&host_run_cache_dir(&tool.id))
                            ));
                            prepared_cache = Some(cache_root);
                        }
                        Err(cache_error) => {
                            let _ = remove_dir_all_retry(&cache_root);
                            detail.push_str(&format!("\n本机运行缓存验证也失败：{}", cache_error));
                        }
                    }
                }
                Err(cache_error) => {
                    detail.push_str(&format!("\n建立本机运行缓存失败：{}", cache_error));
                }
            }
        }

        if local_run_note.is_none() {
            cleanup_staging(&staging);
            // Give antivirus / crashed children a moment to release handles.
            std::thread::sleep(std::time::Duration::from_millis(400));
            if let Err(rollback_error) = rollback_staged_install(app, tool) {
                detail.push_str(&format!("\n回滚失败：{}", rollback_error));
            }
            persist_action_state(app, &resolved_tool, false, Some(package_name), &detail)?;
            return Ok(ToolCommandResult {
                tool_id: resolved_tool.id.clone(),
                action: if is_update { "update" } else { "install" }.to_string(),
                success: false,
                message: format!("{} 安装后验证失败", resolved_tool.name),
                output: detail,
            });
        }
    }

    cleanup_staging(&staging);

    if let Some(note) = local_run_note {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&note);
    }

    commit_install_with_cache(app, &resolved_tool, prepared_cache.as_deref())?;
    persist_custom_tool_definition(app, &resolved_tool)?;
    persist_action_state(
        app,
        &resolved_tool,
        true,
        Some(package_name.clone()),
        &combined,
    )?;

    Ok(ToolCommandResult {
        tool_id: resolved_tool.id.clone(),
        action: if is_update { "update" } else { "install" }.to_string(),
        success: true,
        message: if combined.contains("本机 SSD 运行缓存") {
            format!("{} 已安装（本机运行缓存模式）", resolved_tool.name)
        } else if is_update {
            format!("{} 已更新并验证可运行", resolved_tool.name)
        } else {
            format!("{} 已安装并验证可运行", resolved_tool.name)
        },
        output: combined,
    })
}

/// Install an npm AI-CLI package into a staging directory on the local SSD
/// (env::temp_dir()) instead of directly onto the (possibly slow) portable
/// drive. Returns `(staging_path, keep_warm)` on success.
fn create_host_staging_dir(tool: &ToolDefinition, category: &str) -> Result<PathBuf, AppError> {
    let staging_root = env::temp_dir().join("portable-ai-dev-kit").join(category);
    fs::create_dir_all(&staging_root)?;
    let unique = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "t".to_string())
        .replace(':', "-");
    let staging = staging_root.join(format!("{}-{}", tool.id, unique));
    fs::create_dir_all(&staging)?;
    Ok(staging)
}

fn host_warm_npm_staging_dir(tool: &ToolDefinition) -> Result<PathBuf, AppError> {
    let staging = env::temp_dir()
        .join("portable-ai-dev-kit")
        .join("npm-warm")
        .join(&tool.id);
    fs::create_dir_all(&staging)?;
    Ok(staging)
}

fn fetch_npm_target_version(app: &AppState, registry: &str, package_spec: &str) -> Option<String> {
    let node_root = app.path("apps/node");
    let mut command = portable_npm_command(app).ok()?;
    command
        .arg("view")
        .arg(package_spec)
        .arg("version")
        .arg("--registry")
        .arg(registry)
        .arg("--fetch-retries")
        .arg("1")
        .arg("--fetch-timeout")
        .arg("10000");
    apply_portable_env(app, &mut command);
    let local_cache = env::temp_dir()
        .join("portable-ai-dev-kit")
        .join("npm-cache");
    let _ = fs::create_dir_all(&local_cache);
    command.env("NPM_CONFIG_CACHE", display_path(&local_cache));
    prepend_path(&mut command, &node_root);

    let output = run_command_with_timeout(command, std::time::Duration::from_secs(15))?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .lines()
        .last()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if version.is_empty() || version.contains(char::is_whitespace) {
        None
    } else {
        Some(version)
    }
}

fn npm_update_spec(spec: &str) -> String {
    let trimmed = spec.trim();
    if let Some(rest) = trimmed.strip_prefix('@') {
        if let Some(slash) = rest.find('/') {
            if rest[slash + 1..].contains('@') {
                return trimmed.to_string();
            }
            return format!("{}@latest", trimmed);
        }
    }
    if trimmed.contains('@') {
        trimmed.to_string()
    } else {
        format!("{}@latest", trimmed)
    }
}

fn install_npm_tool_to_staging(
    app: &AppState,
    settings: &Settings,
    tool: &ToolDefinition,
    timeout: std::time::Duration,
    is_update: bool,
) -> Result<(PathBuf, bool), AppError> {
    let node_root = app.path("apps/node");
    validate_portable_npm(app).map_err(AppError::Message)?;
    let package_name = tool
        .package_name
        .as_ref()
        .ok_or_else(|| AppError::Message(format!("{} 未配置 npm 包", tool.name)))?;
    let install_spec = if is_update {
        npm_update_spec(package_name)
    } else {
        package_name.clone()
    };
    let registry = resolve_registry(app, settings)?;

    // Reuse a warm local SSD staging tree for updates so npm only updates
    // changed dependencies instead of unpacking the entire tree from scratch.
    let (staging, keep_warm) = if is_update {
        (host_warm_npm_staging_dir(tool)?, true)
    } else {
        (create_host_staging_dir(tool, "npm-staging")?, false)
    };
    let pkg_json_path = staging.join("package.json");
    if !pkg_json_path.exists() {
        fs::write(
            &pkg_json_path,
            "{\"name\":\"portable-ai-tool\",\"private\":true}\n",
        )?;
    }

    // Local npm cache so cache reads/writes never hit the slow drive.
    let local_cache = env::temp_dir()
        .join("portable-ai-dev-kit")
        .join("npm-cache");
    fs::create_dir_all(&local_cache)?;

    let mut command = portable_npm_command(app)?;
    command
        .arg("install")
        .arg("--prefix")
        .arg(display_path(&staging))
        .arg(&install_spec)
        .arg("--no-fund")
        .arg("--no-audit")
        .arg("--prefer-offline")
        .arg("--fetch-retries")
        .arg("1")
        .arg("--fetch-timeout")
        .arg("30000")
        .arg("--fetch-retry-mintimeout")
        .arg("1000")
        .arg("--fetch-retry-maxtimeout")
        .arg("5000")
        .arg("--registry")
        .arg(&registry)
        .current_dir(display_path(&staging));
    apply_portable_env(app, &mut command);
    // Override the cache to the LOCAL drive (apply_portable_env set it to the
    // portable drive's cache/npm). Set AFTER apply_portable_env so we win.
    command.env("NPM_CONFIG_CACHE", display_path(&local_cache));
    // Note: packages like `@openai/codex` deliver their platform binary via
    // optionalDependencies (`@openai/codex-win32-x64`), so only omit optionals
    // for packages known not to rely on them.
    if package_name.starts_with("@earendil-works/pi-coding-agent") {
        command.args(["--omit=optional", "--ignore-scripts"]);
    }
    prepend_path(&mut command, &node_root);

    let output = match run_command_with_timeout(command, timeout) {
        Some(output) => output,
        None => {
            let _ = remove_dir_all_retry(&staging);
            return Err(AppError::Message(format!(
                "{} 安装超时，请检查网络或 npm 源后重试。",
                tool.name
            )));
        }
    };
    let combined = command_output(&output);
    if !output.status.success() {
        let _ = remove_dir_all_retry(&staging);
        return Err(AppError::Message(format!(
            "{} 安装失败\n{}",
            tool.name, combined
        )));
    }

    if !staging.join("node_modules").exists() {
        let _ = remove_dir_all_retry(&staging);
        return Err(AppError::Message(format!(
            "{} 安装后未生成 node_modules\n{}",
            tool.name, combined
        )));
    }

    Ok((staging, keep_warm))
}

/// Read an npm package's declared `bin` field instead of inferring a command
/// from its package name. The two names are frequently different.
fn resolve_npm_tool_definition(
    staging: &Path,
    tool: &ToolDefinition,
) -> Result<ToolDefinition, AppError> {
    let package_spec = tool
        .package_name
        .as_deref()
        .ok_or_else(|| AppError::Message(format!("{} 未配置 npm 包", tool.name)))?;
    let package_name = npm_package_name(package_spec)?;
    let package_json = staging
        .join("node_modules")
        .join(&package_name)
        .join("package.json");
    let raw = fs::read_to_string(&package_json).map_err(|error| {
        AppError::Message(format!(
            "{} 安装后未找到 npm 包元数据 {}: {}",
            tool.name,
            display_path(&package_json),
            error
        ))
    })?;
    let metadata: serde_json::Value = serde_json::from_str(&raw)?;
    let preferred = tool
        .host_version_command
        .first()
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty());
    let bin_name = npm_bin_name(metadata.get("bin"), &package_name, preferred)?;
    validate_npm_bin_name(&bin_name)?;

    let bin_path = format!("node_modules/.bin/{}.cmd", bin_name);
    let staging_entry = staging.join(bin_path.replace('/', "\\"));
    if !staging_entry.is_file() {
        return Err(AppError::Message(format!(
            "{} 安装后未生成声明的启动入口：{}",
            tool.name,
            display_path(&staging_entry)
        )));
    }

    let mut resolved = tool.clone();
    resolved.version_command = vec![bin_path.clone(), "--version".to_string()];
    resolved.host_version_command = vec![bin_name.clone(), "--version".to_string()];
    resolved.bin_paths = vec![bin_path.clone()];
    resolved.run_command = vec![bin_path.clone()];
    resolved.login_command = vec![bin_path];
    Ok(resolved)
}

fn npm_package_name(spec: &str) -> Result<String, AppError> {
    let spec = spec.trim();
    if spec.is_empty() || spec.starts_with("npm:") || spec.contains('/') && !spec.starts_with('@') {
        return Err(AppError::Message(format!("不支持的 npm 包标识：{}", spec)));
    }
    if let Some(rest) = spec.strip_prefix('@') {
        let slash = rest
            .find('/')
            .ok_or_else(|| AppError::Message(format!("无效的 scoped npm 包标识：{}", spec)))?;
        let after_name = &rest[slash + 1..];
        let name_end = after_name.find('@').unwrap_or(after_name.len());
        return Ok(format!("@{}/{}", &rest[..slash], &after_name[..name_end]));
    }
    Ok(spec.split('@').next().unwrap_or_default().to_string())
}

fn npm_bin_name(
    bin: Option<&serde_json::Value>,
    package_name: &str,
    preferred: Option<&str>,
) -> Result<String, AppError> {
    let package_tail = package_name
        .rsplit('/')
        .next()
        .unwrap_or(package_name)
        .to_string();
    match bin {
        Some(serde_json::Value::String(_)) => Ok(package_tail),
        Some(serde_json::Value::Object(entries)) => {
            if let Some(preferred) = preferred.filter(|name| entries.contains_key(*name)) {
                return Ok(preferred.to_string());
            }
            if entries.len() == 1 {
                return entries
                    .keys()
                    .next()
                    .cloned()
                    .ok_or_else(|| AppError::Message("npm bin 为空".to_string()));
            }
            if entries.contains_key(&package_tail) {
                return Ok(package_tail);
            }
            let choices = entries.keys().cloned().collect::<Vec<_>>().join(", ");
            Err(AppError::Message(format!(
                "npm 包声明了多个可执行入口（{}），请在工具配方中明确选择入口",
                choices
            )))
        }
        _ => Err(AppError::Message(
            "npm 包未声明可执行入口 bin，不能作为 AI CLI 安装".to_string(),
        )),
    }
}

fn validate_npm_bin_name(value: &str) -> Result<(), AppError> {
    if value.is_empty()
        || value.contains(['/', '\\', ':'])
        || value.contains("..")
        || value.chars().any(char::is_control)
    {
        return Err(AppError::Message(format!(
            "npm 可执行入口不安全：{}",
            value
        )));
    }
    Ok(())
}

fn verify_tool_at_root(
    app: &AppState,
    tool: &ToolDefinition,
    root: &Path,
    timeout: std::time::Duration,
) -> Result<String, AppError> {
    verify_tool_at_root_with_options(app, tool, root, timeout, true, None)
}

fn verify_tool_at_root_with_options(
    app: &AppState,
    tool: &ToolDefinition,
    root: &Path,
    timeout: std::time::Duration,
    disable_auto_update: bool,
    registry: Option<&str>,
) -> Result<String, AppError> {
    let command = tool
        .version_command
        .first()
        .ok_or_else(|| AppError::Message(format!("{} 未配置安装后验证命令", tool.name)))?;
    let executable = root.join(command.replace('/', "\\"));
    if !executable.is_file() {
        return Err(AppError::Message(format!(
            "{} 安装后未找到启动入口：{}",
            tool.name,
            display_path(&executable)
        )));
    }

    let mut probe = Command::new(&executable);
    probe.args(tool.version_command.iter().skip(1));
    probe.current_dir(root);
    apply_portable_env(app, &mut probe);
    // Always suppress background auto-updaters during verification probes.
    probe
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
        .env("PORTABLE_AI_DISABLE_BG_UPDATE", "1");
    if disable_auto_update {
        probe.env("PORTABLE_AI_DISABLE_AUTO_UPDATE", "1");
    }
    if let Some(reg) = registry {
        probe.env("NPM_CONFIG_REGISTRY", reg);
    }
    if freebuff_family_package(tool).is_some() {
        let bin_cache = display_path(&host_run_cache_dir(&format!("{}-bin", tool.id)));
        probe.env("PORTABLE_AI_BIN_CACHE_DIR", bin_cache);
    }
    // When probing a host SSD run-cache (outside the kit root), keep TEMP on
    // the host drive — Bun standalones are sensitive to slow/removable temp.
    if !root.starts_with(&app.root) {
        let host_temp = display_path(&env::temp_dir());
        probe.env("TEMP", &host_temp).env("TMP", &host_temp);
    }
    prepend_portable_paths(app, &mut probe);
    let output = run_command_with_timeout(probe, timeout)
        .ok_or_else(|| AppError::Message(format!("{} 安装后验证超时", tool.name)))?;
    if !output.status.success() {
        return Err(AppError::Message(format!(
            "{} 安装后验证命令失败：{}",
            tool.name,
            command_output(&output)
        )));
    }
    Ok(command_output(&output))
}

fn verify_installed_tool(app: &AppState, tool: &ToolDefinition) -> Result<String, AppError> {
    verify_tool_at_root(
        app,
        tool,
        &app.path(&tool.base_path),
        POST_DEPLOY_VERIFY_TIMEOUT,
    )
}

fn persist_custom_tool_definition(app: &AppState, tool: &ToolDefinition) -> Result<(), AppError> {
    if !tool.id.starts_with("custom-") {
        return Ok(());
    }
    let custom_path = app.path(CUSTOM_TOOLS_PATH);
    if !custom_path.exists() {
        return Ok(());
    }
    let raw = fs::read_to_string(&custom_path)?;
    let mut custom: CustomToolsFile = serde_json::from_str(&raw)?;
    let Some(saved) = custom.tools.iter_mut().find(|saved| saved.id == tool.id) else {
        return Ok(());
    };
    *saved = tool.clone();
    let temp_path = app.path("config/custom-tools.json.tmp");
    fs::write(&temp_path, serde_json::to_string_pretty(&custom)?)?;
    fs::rename(temp_path, custom_path)?;
    Ok(())
}

/// Move a freshly-installed staging tree into the tool's final base path on
/// the portable drive, with rollback to the previous install on failure.
///
/// `staging` contains the complete replacement tool tree. The previous install,
/// if any, is preserved under <tool_id>-backup until the new tree is confirmed
/// in place; it is removed on success and restored on failure.
///
/// On same-volume rename success, `staging` is consumed (now lives at the
/// destination). On cross-device copy success, `staging` is intentionally
/// left intact so the caller can promote it into a host SSD run-cache when
/// the portable copy cannot execute (Bun sentinel crash on USB).
fn swap_staged_install_into_place(
    app: &AppState,
    tool: &ToolDefinition,
    staging: &Path,
) -> Result<(), AppError> {
    operations::check()?;
    let destination = app.path(&tool.base_path);
    let backup = app.path(&format!("cache/extract/{}-backup", tool.id));

    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(app.path("cache/extract"))?;

    // An existing backup may be the only recoverable copy after a failed
    // rollback or interrupted install. Never discard it on the next attempt.
    if backup.exists() {
        return Err(AppError::Message(format!(
            "{} 存在尚未处理的安装备份：{}；请先恢复或确认该备份后再重试安装。",
            tool.name,
            display_path(&backup)
        )));
    }

    let had_existing = destination.exists();

    // Cross-volume update (e.g. host SSD staging -> USB portable drive) when an
    // existing tree is already present: perform an incremental diff-sync with a
    // minimal diff-backup instead of renaming the entire destination out and
    // rewriting/deleting hundreds of unchanged files on slow flash storage.
    if had_existing && !same_volume(staging, &destination) {
        return incremental_sync_with_backup(staging, &destination, &backup)
            .map_err(|error| rollback_install_error(app, tool, error));
    }

    // Preserve current install as rollback target. Rename (not copy) so this
    // is cheap even on a slow drive.
    if had_existing {
        fs::rename(&destination, &backup)?;
    }

    if let Err(error) = fs::rename(staging, &destination) {
        // Cross-device rename (os error 17): staging is on local SSD but
        // destination is on the portable USB drive (fresh install). Fall back
        // to copy instead of failing the entire install. Leave staging in place
        // for optional host run-cache promotion.
        if error.kind() == io::ErrorKind::CrossesDevices {
            #[cfg(target_os = "windows")]
            {
                return copy_with_robocopy(staging, &destination)
                    .map_err(|error| rollback_install_error(app, tool, error));
            }

            #[cfg(not(target_os = "windows"))]
            {
                return copy_dir_all(staging, &destination)
                    .map_err(|error| rollback_install_error(app, tool, error));
            }
        }

        // Roll back to the previous install if we can.
        return Err(rollback_install_error(app, tool, AppError::Io(error)));
    }

    Ok(())
}

fn same_volume(a: &Path, b: &Path) -> bool {
    let a_str = display_path(a);
    let b_str = display_path(b);
    let prefix = |s: &str| -> Option<String> {
        match Path::new(s).components().next()? {
            Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
            Component::RootDir => Some("/".to_string()),
            _ => None,
        }
    };
    match (prefix(&a_str), prefix(&b_str)) {
        (Some(pa), Some(pb)) => pa == pb,
        _ => false,
    }
}

fn collect_relative_files(
    root: &Path,
    current: &Path,
    out: &mut BTreeMap<PathBuf, PathBuf>,
) -> Result<(), AppError> {
    operations::check()?;
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_relative_files(root, &path, out)?;
        } else if file_type.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                out.insert(rel.to_path_buf(), path);
            }
        }
    }
    Ok(())
}

fn files_are_identical(a: &Path, b: &Path) -> io::Result<bool> {
    let meta_a = fs::metadata(a)?;
    let meta_b = fs::metadata(b)?;
    if meta_a.len() != meta_b.len() {
        return Ok(false);
    }
    let mut file_a = fs::File::open(a)?;
    let mut file_b = fs::File::open(b)?;
    let mut buf_a = [0u8; 64 * 1024];
    let mut buf_b = [0u8; 64 * 1024];
    loop {
        let n_a = file_a.read(&mut buf_a)?;
        if n_a == 0 {
            return Ok(true);
        }
        let mut read_b = 0;
        while read_b < n_a {
            let n_b = file_b.read(&mut buf_b[read_b..n_a])?;
            if n_b == 0 {
                return Ok(false);
            }
            read_b += n_b;
        }
        if buf_a[..n_a] != buf_b[..n_a] {
            return Ok(false);
        }
    }
}

fn move_to_backup(source: &Path, backup_file: &Path) -> Result<(), AppError> {
    if let Some(parent) = backup_file.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(source, backup_file).is_err() {
        fs::copy(source, backup_file)?;
        fs::remove_file(source)?;
    }
    Ok(())
}

fn prune_empty_dirs(dir: &Path, root: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            prune_empty_dirs(&path, root);
        }
    }
    if dir != root {
        let _ = fs::remove_dir(dir);
    }
}

fn incremental_sync_with_backup(
    staging: &Path,
    destination: &Path,
    backup: &Path,
) -> Result<(), AppError> {
    operations::check()?;
    let mut staging_files = BTreeMap::new();
    collect_relative_files(staging, staging, &mut staging_files)?;

    let mut dest_files = BTreeMap::new();
    if destination.exists() {
        collect_relative_files(destination, destination, &mut dest_files)?;
    }

    fs::create_dir_all(backup)?;
    fs::write(backup.join(DIFF_BACKUP_MARKER), "v1\n")?;
    let backup_files_root = backup.join("files");
    let mut added_files: Vec<String> = Vec::new();

    let flush_added = |added: &[String]| {
        if !added.is_empty() {
            let _ = fs::write(backup.join(DIFF_BACKUP_ADDED_FILE), added.join("\n"));
        }
    };

    let sync_result: Result<(), AppError> = (|| {
        // 1. Move removed files from destination into backup (instant rename on same drive).
        for (rel, dest_path) in &dest_files {
            operations::check()?;
            if !staging_files.contains_key(rel) {
                move_to_backup(dest_path, &backup_files_root.join(rel))?;
            }
        }

        // 2. Copy only new or modified files from staging into destination.
        for (rel, staging_path) in &staging_files {
            operations::check()?;
            let dest_path = destination.join(rel);
            if dest_files.contains_key(rel) {
                if files_are_identical(staging_path, &dest_path).unwrap_or(false) {
                    continue;
                }
                move_to_backup(&dest_path, &backup_files_root.join(rel))?;
            } else {
                added_files.push(rel.to_string_lossy().replace('\\', "/"));
            }
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(staging_path, &dest_path)?;
        }

        prune_empty_dirs(destination, destination);
        Ok(())
    })();

    flush_added(&added_files);
    sync_result
}

#[cfg(target_os = "windows")]
fn copy_with_robocopy(source: &Path, destination: &Path) -> Result<(), AppError> {
    let mut command = Command::new("robocopy.exe");
    // `AppState` roots come from current_exe(), which carries the `\\?\`
    // extended prefix on Windows. robocopy misparses that prefix on USB
    // volumes (error 53), so always pass plain drive/UNC paths.
    // Omit `/J` (unbuffered I/O) because it severely penalizes small-file
    // writes on USB flash drives; add `/FFT` for FAT32/exFAT 2s mtime accuracy.
    command
        .arg(display_path(source))
        .arg(display_path(destination))
        .args([
            "/MIR", "/FFT", "/MT:8", "/R:2", "/W:1", "/NDL", "/NFL", "/NJH", "/NJS",
        ]);
    let output = run_command_with_timeout(command, EXPAND_TIMEOUT).ok_or_else(|| {
        operations::check()
            .err()
            .unwrap_or_else(|| AppError::Message("文件部署失败或超时".into()))
    })?;
    if output.status.code().unwrap_or(8) >= 8 {
        return Err(AppError::Message(format!(
            "文件部署失败：{}",
            command_output(&output)
        )));
    }
    Ok(())
}

fn rollback_install_error(app: &AppState, tool: &ToolDefinition, error: AppError) -> AppError {
    match operations::without_cancellation(|| rollback_staged_install(app, tool)) {
        Ok(()) => error,
        Err(rollback) => AppError::Message(format!("{}\n回滚失败：{}", error, rollback)),
    }
}

fn replace_destination_from_staging(
    app: &AppState,
    tool: &ToolDefinition,
    staging: &Path,
) -> Result<(), AppError> {
    let destination = app.path(&tool.base_path);
    if destination.exists() {
        remove_dir_all_retry(&destination)?;
    }
    #[cfg(target_os = "windows")]
    {
        copy_with_robocopy(staging, &destination)
    }
    #[cfg(not(target_os = "windows"))]
    {
        copy_dir_all(staging, &destination)
    }
}

fn commit_staged_install(app: &AppState, tool: &ToolDefinition) -> Result<(), AppError> {
    if let Err(error) = operations::begin_commit() {
        return Err(rollback_install_error(app, tool, error));
    }
    let backup = app.path(&format!("cache/extract/{}-backup", tool.id));
    if backup.exists() {
        remove_dir_all_retry(&backup)?;
    }
    Ok(())
}

/// Commit the deployment and settle the host run cache in one step. The
/// portable tree is committed first (that is the only cancellation boundary),
/// then a prepared cache is registered or a stale one is dropped.
fn commit_install_with_cache(
    app: &AppState,
    tool: &ToolDefinition,
    prepared_cache: Option<&Path>,
) -> Result<(), AppError> {
    commit_staged_install(app, tool)?;
    match prepared_cache {
        Some(cache) => {
            let version = portable_npm_package_version_from_path(cache, tool)
                .or_else(|| portable_npm_package_version(app, tool))
                .unwrap_or_else(|| "unknown".into());
            // The cache already carries a stamp from `prepare_local_run_cache`;
            // refreshing it stays best-effort so a committed install is never
            // reported as failed over cache metadata.
            let _ = write_run_cache_stamp(cache, &version);
            register_local_run_tool(app, tool)
        }
        None => {
            // The portable tree launches natively — drop any stale host cache.
            unregister_local_run_tool(app, &tool.id);
            Ok(())
        }
    }
}

fn rollback_staged_install(app: &AppState, tool: &ToolDefinition) -> Result<(), AppError> {
    let destination = app.path(&tool.base_path);
    let backup = app.path(&format!("cache/extract/{}-backup", tool.id));
    if backup.join(DIFF_BACKUP_MARKER).exists() {
        let added_path = backup.join(DIFF_BACKUP_ADDED_FILE);
        if let Ok(content) = fs::read_to_string(&added_path) {
            for line in content.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let target = destination.join(line.replace('/', "\\"));
                if target.exists() {
                    let _ = fs::remove_file(&target);
                }
            }
        }
        let backup_files_root = backup.join("files");
        if backup_files_root.exists() {
            let mut backed_up = BTreeMap::new();
            collect_relative_files(&backup_files_root, &backup_files_root, &mut backed_up)?;
            for (rel, src) in backed_up {
                let target = destination.join(&rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                if target.exists() {
                    let _ = fs::remove_file(&target);
                }
                if fs::rename(&src, &target).is_err() {
                    fs::copy(&src, &target)?;
                }
            }
        }
        if destination.exists() {
            prune_empty_dirs(&destination, &destination);
        }
        remove_dir_all_retry(&backup).map_err(|error| {
            AppError::Message(format!(
                "已恢复旧版本，但清理差异备份失败：{}（{}）",
                error,
                display_path(&backup)
            ))
        })?;
        return Ok(());
    }
    if destination.exists() {
        remove_dir_all_retry(&destination).map_err(|error| {
            AppError::Message(format!(
                "无法移除失败的安装 {}：{}；恢复备份（如有）仍保留在 {}。",
                display_path(&destination),
                error,
                display_path(&backup)
            ))
        })?;
    }
    if backup.exists() {
        fs::rename(&backup, &destination).map_err(|error| {
            AppError::Message(format!(
                "无法恢复旧版本：{}；备份仍保留在 {}。",
                error,
                display_path(&backup)
            ))
        })?;
    }
    Ok(())
}

/// Retry directory deletion when Windows reports ERROR_SHARING_VIOLATION
/// (os error 32) — common after a just-crashed Bun process still holds handles.
fn remove_dir_all_retry(path: &Path) -> Result<(), AppError> {
    const ATTEMPTS: u32 = 10;
    let mut last_error = None;
    for attempt in 0..ATTEMPTS {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(_) if !path.exists() => return Ok(()),
            Err(error) => {
                let sharing = error.raw_os_error() == Some(32)
                    || error.kind() == io::ErrorKind::PermissionDenied;
                last_error = Some(error);
                if !sharing || attempt + 1 == ATTEMPTS {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(150 * (attempt as u64 + 1)));
            }
        }
    }
    Err(AppError::Io(last_error.unwrap_or_else(|| {
        io::Error::other("remove_dir_all_retry failed")
    })))
}

fn looks_like_portable_binary_crash(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    let go_runtime_fault = lower.contains("unexpected fault address")
        && lower.contains("fatal error: fault")
        && (lower.contains("internal/runtime/maps.memhashaes")
            || lower.contains("signal 0xc0000005"));
    lower.contains("sentinel mismatch")
        || lower.contains("bun has crashed")
        || lower.contains("not compatible with the version of windows")
        || (lower.contains("panic(main thread)") && lower.contains("bun"))
        || go_runtime_fault
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalRunRegistry {
    #[serde(default)]
    tools: BTreeMap<String, LocalRunEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalRunEntry {
    source_version: String,
}

fn host_run_cache_root() -> PathBuf {
    let base = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| env::var_os("TEMP").map(PathBuf::from))
        .unwrap_or_else(env::temp_dir);
    base.join("Portable-AI-Dev-Kit").join("run-cache")
}

fn host_run_cache_dir(tool_id: &str) -> PathBuf {
    host_run_cache_root().join(tool_id)
}

fn load_local_run_registry(app: &AppState) -> LocalRunRegistry {
    let path = app.path(LOCAL_RUN_REGISTRY_PATH);
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_local_run_registry(app: &AppState, registry: &LocalRunRegistry) -> Result<(), AppError> {
    let path = app.path(LOCAL_RUN_REGISTRY_PATH);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp_path = app.path("state/local-run-tools.json.tmp");
    fs::write(&temp_path, serde_json::to_string_pretty(registry)?)?;
    fs::rename(temp_path, path)?;
    Ok(())
}

fn register_local_run_tool(app: &AppState, tool: &ToolDefinition) -> Result<(), AppError> {
    let version = portable_npm_package_version(app, tool).unwrap_or_else(|| "unknown".into());
    let mut registry = load_local_run_registry(app);
    registry.tools.insert(
        tool.id.clone(),
        LocalRunEntry {
            source_version: version,
        },
    );
    save_local_run_registry(app, &registry)
}

fn unregister_local_run_tool(app: &AppState, tool_id: &str) {
    let mut registry = load_local_run_registry(app);
    if registry.tools.remove(tool_id).is_some() {
        let _ = save_local_run_registry(app, &registry);
    }
    let cache = host_run_cache_dir(tool_id);
    if cache.exists() {
        let _ = remove_dir_all_retry(&cache);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PortableBundleMeta {
    version: String,
    package_name: Option<String>,
    file_count: usize,
    archive_size: u64,
    #[serde(default)]
    bin_paths: Vec<String>,
}

fn load_portable_bundle_meta(base: &Path) -> Option<PortableBundleMeta> {
    let archive_path = base.join(PORTABLE_BUNDLE_ARCHIVE);
    let meta_path = base.join(PORTABLE_BUNDLE_META);
    if !archive_path.is_file() || !meta_path.is_file() {
        return None;
    }
    let raw = fs::read_to_string(meta_path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn bundle_stamp(meta: &PortableBundleMeta) -> String {
    format!("bundle:{}:{}", meta.version, meta.archive_size)
}

fn count_files_up_to(dir: &Path, limit: usize) -> usize {
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                count += 1;
                if count >= limit {
                    return count;
                }
            }
        }
    }
    count
}

fn pack_directory_to_tar_gz(source: &Path, archive: &Path) -> Result<(), AppError> {
    operations::check()?;
    if let Some(parent) = archive.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tar = Command::new("tar.exe");
    tar.arg("-czf")
        .arg(display_path(archive))
        .arg("-C")
        .arg(display_path(source))
        .arg(".");
    let output = run_command_with_timeout(tar, EXPAND_TIMEOUT).ok_or_else(|| {
        operations::check()
            .err()
            .unwrap_or_else(|| AppError::Message("归档打包超时或已取消".to_string()))
    })?;
    if !output.status.success() {
        let _ = fs::remove_file(archive);
        return Err(AppError::Message(format!(
            "单包归档打包失败：{}",
            command_output(&output)
        )));
    }
    Ok(())
}

fn extract_tar_gz_to_directory(archive: &Path, destination: &Path) -> Result<(), AppError> {
    operations::check()?;
    fs::create_dir_all(destination)?;
    let mut tar = Command::new("tar.exe");
    tar.arg("-xzf")
        .arg(display_path(archive))
        .arg("-C")
        .arg(display_path(destination));
    let output = run_command_with_timeout(tar, EXPAND_TIMEOUT).ok_or_else(|| {
        operations::check()
            .err()
            .unwrap_or_else(|| AppError::Message("单包归档解压超时或已取消".to_string()))
    })?;
    let ok = output.status.success()
        || (tar_output_only_has_timestamp_warnings(&output)
            && directory_has_entries(destination).unwrap_or(false));
    if !ok {
        return Err(AppError::Message(format!(
            "单包归档解压失败：{}",
            command_output(&output)
        )));
    }
    Ok(())
}

fn deploy_npm_as_portable_bundle(
    app: &AppState,
    tool: &ToolDefinition,
    staging: &Path,
    keep_warm: bool,
    package_name: &str,
    is_update: bool,
    mut combined: String,
) -> Result<ToolCommandResult, AppError> {
    operations::check()?;
    let backup = app.path(&format!("cache/extract/{}-backup", tool.id));
    if backup.exists() {
        return Err(AppError::Message(format!(
            "{} 存在尚未处理的安装备份：{}；请先恢复或确认该备份后再重试安装。",
            tool.name,
            display_path(&backup)
        )));
    }

    let unique = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "t".to_string())
        .replace(':', "-");
    let tmp_archive = env::temp_dir()
        .join("portable-ai-dev-kit")
        .join("bundle-tmp")
        .join(format!("{}-{}.tar.gz", tool.id, unique));
    pack_directory_to_tar_gz(staging, &tmp_archive)?;

    let archive_size = fs::metadata(&tmp_archive)?.len();
    let version = portable_npm_package_version_from_path(staging, tool)
        .unwrap_or_else(|| "unknown".to_string());
    let file_count = count_files_up_to(staging, usize::MAX);
    let meta = PortableBundleMeta {
        version: version.clone(),
        package_name: tool.package_name.clone(),
        file_count,
        archive_size,
        bin_paths: tool.bin_paths.clone(),
    };
    let stamp = bundle_stamp(&meta);

    // Sync local SSD run-cache directly on the host SSD (never re-reading USB).
    let cache = host_run_cache_dir(&tool.id);
    if let Some(parent) = cache.parent() {
        fs::create_dir_all(parent)?;
    }
    if !keep_warm {
        if cache.exists() {
            remove_dir_all_retry(&cache)?;
        }
        if fs::rename(staging, &cache).is_err() {
            #[cfg(target_os = "windows")]
            copy_with_robocopy(staging, &cache)?;
            #[cfg(not(target_os = "windows"))]
            copy_dir_all(staging, &cache)?;
            let _ = remove_dir_all_retry(staging);
        }
    } else {
        #[cfg(target_os = "windows")]
        copy_with_robocopy(staging, &cache)?;
        #[cfg(not(target_os = "windows"))]
        {
            if cache.exists() {
                remove_dir_all_retry(&cache)?;
            }
            copy_dir_all(staging, &cache)?;
        }
    }
    write_run_cache_stamp(&cache, &stamp)?;

    // Verify the hydrated SSD run-cache before touching the portable drive.
    if let Err(error) = verify_tool_at_root(app, tool, &cache, POST_DEPLOY_VERIFY_TIMEOUT) {
        let _ = fs::remove_file(&tmp_archive);
        return Err(error);
    }

    // Commit boundary: write ONLY 2 sequential files to the portable drive.
    operations::begin_commit()?;
    let destination = app.path(&tool.base_path);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    if destination.exists() && load_portable_bundle_meta(&destination).is_none() {
        // Migrating an old loose-file tree (e.g. 16k files) to bundle mode:
        // move it aside with an instant O(1) rename instead of blocking 15+ min
        // deleting thousands of files synchronously on slow flash storage.
        let legacy_dir = app.path(&format!("cache/extract/_legacy-{}-{}", tool.id, unique));
        if let Some(parent) = legacy_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&destination, &legacy_dir)?;
    }
    fs::create_dir_all(&destination)?;

    let final_archive = destination.join(PORTABLE_BUNDLE_ARCHIVE);
    let final_archive_tmp = destination.join(format!("{}.tmp", PORTABLE_BUNDLE_ARCHIVE));
    fs::copy(&tmp_archive, &final_archive_tmp)?;
    fs::rename(&final_archive_tmp, &final_archive)?;
    let _ = fs::remove_file(&tmp_archive);

    let final_meta = destination.join(PORTABLE_BUNDLE_META);
    let final_meta_tmp = destination.join(format!("{}.tmp", PORTABLE_BUNDLE_META));
    fs::write(&final_meta_tmp, serde_json::to_string_pretty(&meta)?)?;
    fs::rename(&final_meta_tmp, &final_meta)?;

    register_local_run_tool(app, tool)?;
    persist_custom_tool_definition(app, tool)?;

    let bundle_note = format!(
        "{} 已切换为单包归档模式（{} 个文件打包为 {:.1} MB 单文件）并启用本机 SSD 运行缓存：{}",
        tool.name,
        file_count,
        archive_size as f64 / (1024.0 * 1024.0),
        display_path(&cache)
    );
    if !combined.is_empty() {
        combined.push('\n');
    }
    combined.push_str(&bundle_note);

    persist_action_state(app, tool, true, Some(package_name.to_string()), &combined)?;
    Ok(ToolCommandResult {
        tool_id: tool.id.clone(),
        action: if is_update { "update" } else { "install" }.to_string(),
        success: true,
        message: if is_update {
            format!("{} 已更新（单包归档 + SSD 缓存模式）", tool.name)
        } else {
            format!("{} 已安装（单包归档 + SSD 缓存模式）", tool.name)
        },
        output: combined,
    })
}

fn is_local_run_tool(app: &AppState, tool_id: &str) -> bool {
    load_local_run_registry(app).tools.contains_key(tool_id)
}

fn is_local_run_tool_def(app: &AppState, tool: &ToolDefinition) -> bool {
    is_local_run_tool(app, &tool.id)
        || load_portable_bundle_meta(&app.path(&tool.base_path)).is_some()
}

fn portable_npm_package_version(app: &AppState, tool: &ToolDefinition) -> Option<String> {
    let base = app.path(&tool.base_path);
    if let Some(meta) = load_portable_bundle_meta(&base) {
        return Some(meta.version);
    }
    let package_spec = tool.package_name.as_ref()?;
    let package_name = npm_package_name(package_spec).ok()?;
    let package_json = base
        .join("node_modules")
        .join(package_name)
        .join("package.json");
    let content = fs::read_to_string(package_json).ok()?;
    let value: serde_json::Value = serde_json::from_str(&content).ok()?;
    value
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Read the npm package version directly from a given path (host cache,
/// staging dir, etc.) rather than the portable installation tree.
fn portable_npm_package_version_from_path(root: &Path, tool: &ToolDefinition) -> Option<String> {
    let package_spec = tool.package_name.as_ref()?;
    let package_name = npm_package_name(package_spec).ok()?;
    let package_json = root
        .join("node_modules")
        .join(package_name)
        .join("package.json");
    let content = fs::read_to_string(package_json).ok()?;
    let value: serde_json::Value = serde_json::from_str(&content).ok()?;
    value
        .get("version")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn write_run_cache_stamp(cache_root: &Path, version: &str) -> Result<(), AppError> {
    fs::write(cache_root.join(".portable-run-stamp"), version)?;
    Ok(())
}

fn read_run_cache_stamp(cache_root: &Path) -> Option<String> {
    fs::read_to_string(cache_root.join(".portable-run-stamp"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Build (or reuse) a host-local copy of the tool tree used when the portable
/// volume cannot execute Bun standalones.
fn prepare_local_run_cache(
    app: &AppState,
    tool: &ToolDefinition,
    staging: Option<&Path>,
) -> Result<PathBuf, AppError> {
    let cache = host_run_cache_dir(&tool.id);
    if cache.exists() {
        remove_dir_all_retry(&cache)?;
    }
    if let Some(parent) = cache.parent() {
        fs::create_dir_all(parent)?;
    }

    if let Some(staging) = staging.filter(|path| path.exists()) {
        match fs::rename(staging, &cache) {
            Ok(()) => {}
            Err(_) => {
                copy_dir_all(staging, &cache)?;
                let _ = remove_dir_all_retry(staging);
            }
        }
    } else {
        let portable = app.path(&tool.base_path);
        if !portable.exists() {
            return Err(AppError::Message(format!(
                "无法建立本机运行缓存：便携安装目录不存在（{}）",
                display_path(&portable)
            )));
        }
        copy_dir_all(&portable, &cache).map_err(|error| {
            AppError::Message(format!(
                "无法将 {} 复制到本机 SSD 运行缓存。\n\
                 可能原因：磁盘空间不足、权限不够、或便携盘已被拔出。\n\
                 目标路径：{}\n\
                 技术错误：{}",
                tool.name,
                display_path(&cache),
                error
            ))
        })?;
    }

    let version = portable_npm_package_version(app, tool).unwrap_or_else(|| "unknown".into());
    write_run_cache_stamp(&cache, &version)?;
    Ok(cache)
}

/// Ensure a registered local-run tool has a warm host cache matching the
/// portable package version. Rehydrates from the portable bundle or tree when stale.
fn ensure_local_run_cache(app: &AppState, tool: &ToolDefinition) -> Result<PathBuf, AppError> {
    let cache = host_run_cache_dir(&tool.id);
    let base = app.path(&tool.base_path);
    let entry_ok = tool
        .bin_paths
        .first()
        .map(|rel| cache.join(rel.replace('/', "\\")).is_file())
        .unwrap_or(false);

    if let Some(meta) = load_portable_bundle_meta(&base) {
        let wanted = bundle_stamp(&meta);
        if cache.exists()
            && entry_ok
            && read_run_cache_stamp(&cache).as_deref() == Some(wanted.as_str())
        {
            return Ok(cache);
        }
        let unique = OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .unwrap_or_else(|_| "t".to_string())
            .replace(':', "-");
        let tmp_cache = host_run_cache_root().join(format!("{}.hydrate-{}", tool.id, unique));
        if let Some(parent) = tmp_cache.parent() {
            fs::create_dir_all(parent)?;
        }
        let archive = base.join(PORTABLE_BUNDLE_ARCHIVE);
        if let Err(error) = extract_tar_gz_to_directory(&archive, &tmp_cache) {
            let _ = remove_dir_all_retry(&tmp_cache);
            return Err(error);
        }
        if cache.exists() {
            remove_dir_all_retry(&cache)?;
        }
        fs::rename(&tmp_cache, &cache)?;
        write_run_cache_stamp(&cache, &wanted)?;
        return Ok(cache);
    }

    let wanted = portable_npm_package_version(app, tool).unwrap_or_else(|| "unknown".into());
    if cache.exists()
        && entry_ok
        && read_run_cache_stamp(&cache).as_deref() == Some(wanted.as_str())
    {
        return Ok(cache);
    }
    prepare_local_run_cache(app, tool, None)
}

fn resolve_tool_root(app: &AppState, tool: &ToolDefinition) -> PathBuf {
    if is_local_run_tool_def(app, tool) {
        match ensure_local_run_cache(app, tool) {
            Ok(cache) => cache,
            Err(_) => app.path(&tool.base_path),
        }
    } else {
        app.path(&tool.base_path)
    }
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<(), AppError> {
    operations::check()?;
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn portable_npm_command(app: &AppState) -> Result<Command, AppError> {
    let node_root = app.path("apps/node");
    let npm = find_existing_path(&node_root, &["npm.cmd", "node_modules/npm/bin/npm-cli.js"])
        .ok_or_else(|| AppError::Message("Node/npm 尚未安装".to_string()))?;
    if npm
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("js"))
        .unwrap_or(false)
    {
        // npm-cli.js is a JS file; run it through the bundled node.exe.
        let node_exe = find_existing_path(&node_root, &["node.exe"])
            .ok_or_else(|| AppError::Message("Node 可执行文件未找到".to_string()))?;
        let mut command = Command::new(node_exe);
        command.arg(&npm);
        Ok(command)
    } else {
        Ok(Command::new(&npm))
    }
}

fn validate_portable_npm(app: &AppState) -> Result<String, String> {
    let node_root = app.path("apps/node");

    // Fast path: read npm version directly from package.json (O(1) I/O)
    let mut npm_version = String::new();
    let npm_pkg = node_root
        .join("node_modules")
        .join("npm")
        .join("package.json");
    if let Ok(content) = fs::read_to_string(&npm_pkg) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
            if let Some(ver) = v.get("version").and_then(|v| v.as_str()) {
                npm_version = ver.to_string();
            }
        }
    }

    // Verify node.exe can actually run (fast execution, no node_modules I/O)
    let node_exe = find_existing_path(&node_root, &["node.exe"])
        .ok_or_else(|| "Node 可执行文件未找到".to_string())?;
    let mut command = Command::new(&node_exe);
    command
        .arg("--version")
        .current_dir(display_path(&node_root));
    apply_portable_env(app, &mut command);
    prepend_path(&mut command, &node_root);

    let output = run_command_with_timeout(command, std::time::Duration::from_secs(15))
        .ok_or_else(|| "便携 Node/npm 校验超时，请重装 Node.js。".to_string())?;
    if output.status.success() {
        if !npm_version.is_empty() {
            return Ok(npm_version);
        } else {
            // Fallback if package.json was unreadable but node works
            return Ok("unknown".to_string());
        }
    }

    let combined = command_output(&output);
    Err(format!(
        "便携 Node 不完整或无法运行。请先在界面中卸载并重新安装 Node.js，然后再安装 AI CLI。\n{}",
        combined
    ))
}

fn freebuff_family_package(tool: &ToolDefinition) -> Option<&'static str> {
    let spec = tool.package_name.as_deref()?;
    let pkg = npm_package_name(spec).ok()?;
    match pkg.as_str() {
        "freebuff" => Some("freebuff"),
        "codebuff" => Some("codebuff"),
        _ => None,
    }
}

fn patch_freebuff_launcher_at_root(
    root: &Path,
    package_name: &str,
) -> Result<Option<String>, AppError> {
    let pkg_dir = root.join("node_modules").join(package_name);
    let launcher_path = pkg_dir.join("launcher.js");
    if launcher_path.is_file() {
        return patch_freebuff_launcher_file(&launcher_path, package_name);
    }
    let index_path = pkg_dir.join("index.js");
    if index_path.is_file() {
        return patch_freebuff_index_file(&index_path);
    }
    Ok(None)
}

fn patch_freebuff_launcher_file(
    launcher_path: &Path,
    package_name: &str,
) -> Result<Option<String>, AppError> {
    let mut raw = fs::read_to_string(launcher_path)?;
    let had_crlf = raw.contains("\r\n");
    if had_crlf {
        raw = raw.replace("\r\n", "\n");
    }
    let mut notes = Vec::new();
    let mut modified = false;

    if raw.contains("Portable AI Dev Kit launcher patch") {
        notes.push(format!("{} launcher patch already present", package_name));
    } else {
        if raw.contains("requestTimeout: 20000,") {
            raw = raw.replacen("requestTimeout: 20000,", "requestTimeout: 300000,", 1);
            modified = true;
            notes.push("requestTimeout patched to 300000ms".to_string());
        }
        if raw.contains("downloadRequestTimeout: 120000,") {
            raw = raw.replacen(
                "downloadRequestTimeout: 120000,",
                "downloadRequestTimeout: 300000,",
                1,
            );
            modified = true;
            notes.push("downloadRequestTimeout patched to 300000ms".to_string());
        }

        let registry_origin_anchor = "const NPM_REGISTRY_ORIGIN = 'https://registry.npmjs.org'";
        if raw.contains(registry_origin_anchor) {
            raw = raw.replacen(
                registry_origin_anchor,
                "const NPM_REGISTRY_ORIGIN = (process.env.NPM_CONFIG_REGISTRY || 'https://registry.npmjs.org').replace(/\\/+$/, '')",
                1,
            );
            modified = true;
            notes.push("registry origin mirror respected".to_string());
        }

        let registry_anchor = "`https://registry.npmjs.org/${packageName}/latest`";
        if raw.contains(registry_anchor) {
            raw = raw.replacen(
                registry_anchor,
                "`${(process.env.NPM_CONFIG_REGISTRY || 'https://registry.npmjs.org').replace(/\\/+$/, '')}/${packageName}/latest`",
                1,
            );
            modified = true;
            notes.push("registry mirror respected".to_string());
        }

        let ensure_anchor = "async function ensureBinaryReady() {\n    const currentVersion = getCurrentVersion()\n";
        let ensure_replacement = "async function ensureBinaryReady() {\n    // Portable AI Dev Kit launcher patch: skip blocking startup download when a binary is already present\n    if (process.env.PORTABLE_AI_DISABLE_AUTO_UPDATE === '1' && fs.existsSync(CONFIG.binaryPath)) {\n      return\n    }\n    const currentVersion = getCurrentVersion()\n";
        if raw.contains(ensure_anchor) {
            raw = raw.replacen(ensure_anchor, ensure_replacement, 1);
            modified = true;
            notes.push("ensureBinaryReady startup guard patched".to_string());
        }

        let bg_anchor =
            "    setTimeout(() => {\n      checkForUpdates(child, exitListener)\n    }, 100)";
        let bg_replacement = "    // Portable AI Dev Kit disable background update\n    if (process.env.PORTABLE_AI_DISABLE_AUTO_UPDATE !== '1' && process.env.PORTABLE_AI_DISABLE_BG_UPDATE !== '1') {\n      setTimeout(() => {\n        checkForUpdates(child, exitListener)\n      }, 100)\n    }";
        if raw.contains(bg_anchor) {
            raw = raw.replacen(bg_anchor, bg_replacement, 1);
            modified = true;
            notes.push("background checkForUpdates guard patched".to_string());
        }

        let spawn_anchor = "      child = spawn(CONFIG.binaryPath, process.argv.slice(2), {";
        let spawn_replacement = r#"      // Portable AI Dev Kit local binary cache
      let portableExecPath = CONFIG.binaryPath
      const portableCacheDir = process.env.PORTABLE_AI_BIN_CACHE_DIR
      if (portableCacheDir && fs.existsSync(CONFIG.binaryPath)) {
        try {
          fs.mkdirSync(portableCacheDir, { recursive: true })
          const stat = fs.statSync(CONFIG.binaryPath)
          const stamp = `${getCurrentVersion() || 'unknown'}:${stat.size}:${Math.floor(stat.mtimeMs)}`
          const stampFile = path.join(portableCacheDir, '.portable-bin-stamp')
          const cachedBin = path.join(portableCacheDir, CONFIG.binaryName)
          const prevStamp = fs.existsSync(stampFile) ? fs.readFileSync(stampFile, 'utf8').trim() : ''
          if (prevStamp !== stamp || !fs.existsSync(cachedBin)) {
            fs.copyFileSync(CONFIG.binaryPath, cachedBin)
            const srcWasm = path.join(path.dirname(CONFIG.binaryPath), 'tree-sitter.wasm')
            if (fs.existsSync(srcWasm)) {
              fs.copyFileSync(srcWasm, path.join(portableCacheDir, 'tree-sitter.wasm'))
            }
            fs.writeFileSync(stampFile, stamp)
          }
          portableExecPath = cachedBin
        } catch {}
      }
      child = spawn(portableExecPath, process.argv.slice(2), {"#;
        if raw.contains(spawn_anchor) {
            raw = raw.replacen(spawn_anchor, spawn_replacement, 1);
            modified = true;
            notes.push("local SSD binary cache patched".to_string());
        }

        if !modified {
            notes.push(format!(
                "{} launcher.js 结构变化，跳过自动补丁",
                package_name
            ));
        }
    }

    if modified {
        if had_crlf {
            raw = raw.replace('\n', "\r\n");
        }
        fs::write(launcher_path, raw)?;
    }

    Ok(Some(format!(
        "{}: {}",
        notes.join("; "),
        display_path(launcher_path),
    )))
}

#[cfg(test)]
fn patch_freebuff_index(app: &AppState, tool: &ToolDefinition) -> Result<Option<String>, AppError> {
    patch_freebuff_launcher_at_root(&app.path(&tool.base_path), "freebuff")
}

fn patch_freebuff_index_file(index_path: &Path) -> Result<Option<String>, AppError> {
    if !index_path.exists() {
        return Ok(None);
    }

    let mut raw = fs::read_to_string(index_path)?;
    let mut notes = Vec::new();

    if raw.contains("Portable AI Dev Kit stream patch") {
        notes.push("freebuff stream pipeline patch already present".to_string());
    } else {
        // Patch the hardcoded requestTimeout in the same file if possible
        if let Some(timeout_start) = raw.find("requestTimeout: 20000,") {
            let mut updated_raw = String::with_capacity(raw.len() + 10);
            updated_raw.push_str(&raw[..timeout_start]);
            updated_raw.push_str("requestTimeout: 300000,");
            updated_raw.push_str(&raw[timeout_start + 22..]);
            raw = updated_raw;
            notes.push("freebuff requestTimeout patched to 300000ms".to_string());
        }

        // Newer freebuff releases rewrote the download pipeline, so the old
        // anchors may be gone. Skip the patch instead of failing the update.
        let start = raw.find("  res.on('data', (chunk) => {");
        let stream_section = start.and_then(|s| {
            let end_marker =
                "\n\n  const tempBinaryPath = path.join(CONFIG.tempDownloadDir, CONFIG.binaryName)";
            raw[s..].find(end_marker).map(|offset| (s, s + offset))
        });

        let replacement = r#"  const ProgressTransform = require('stream').Transform
  const progress = new ProgressTransform({
    transform(chunk, _encoding, callback) {
      downloadedSize += chunk.length
      const now = Date.now()
      if (now - lastProgressTime >= 100 || downloadedSize === totalSize) {
        lastProgressTime = now
        if (totalSize > 0) {
          const pct = Math.round((downloadedSize / totalSize) * 100)
          term.write(
            `Downloading... ${createProgressBar(pct)} ${pct}% of ${formatBytes(
              totalSize,
            )}`,
          )
        } else {
          term.write(`Downloading... ${formatBytes(downloadedSize)}`)
        }
      }
      callback(null, chunk)
    },
  })

  await new Promise((resolve, reject) => {
    // Portable AI Dev Kit stream patch: attach the whole pipeline synchronously
    // so the response cannot enter flowing mode before gunzip receives data.
    const gunzip = zlib.createGunzip()
    const extract = tar.x({ cwd: CONFIG.tempDownloadDir })
    const fail = (error) => {
      trackUpdateFailed(error.message, version, { stage: 'extraction' })
      reject(error)
    }

    res.on('error', fail)
    progress.on('error', fail)
    gunzip.on('error', fail)
    extract.on('error', fail)
    extract.on('finish', resolve)

    res.pipe(progress).pipe(gunzip).pipe(extract)
  })"#;

        if let Some((start, end)) = stream_section {
            let mut patched = String::with_capacity(raw.len() + replacement.len());
            patched.push_str(&raw[..start]);
            patched.push_str(replacement);
            patched.push_str(&raw[end..]);
            raw = patched;
            notes.push("freebuff stream pipeline patched".to_string());
        } else {
            notes.push("freebuff 新版已重写下载代码，跳过流管道补丁".to_string());
        }
    }

    if raw.contains("Portable AI Dev Kit update restart patch") {
        notes.push("freebuff update restart patch already present".to_string());
    } else {
        let function_marker = "async function checkForUpdates(runningProcess, exitListener) {\n";
        let insert_at = raw
            .find(function_marker)
            .map(|offset| offset + function_marker.len());
        let kill_marker = "            runningProcess.kill('SIGKILL')\n";
        let kill_at = raw.find(kill_marker);
        let term_marker = "        runningProcess.kill('SIGTERM')\n";
        let term_at = raw.find(term_marker);

        let catch_marker = "  } catch (error) {\n    // Ignore update failures\n  }\n}";
        let catch_replacement = r#"  } catch (error) {
    // Portable AI Dev Kit update restart patch: freebuff kills the running
    // binary before replacing it. If the download/extract step fails, restart
    // the old binary instead of dropping the user back to an empty prompt.
    const message = error && error.message ? error.message : String(error)
    console.error(`freebuff update failed: ${message}`)
    if (portableUpdateKilledProcess) {
        const fallbackChild = spawn(CONFIG.binaryPath, process.argv.slice(2), {
        stdio: 'inherit',
        detached: false,
      })

      fallbackChild.on('exit', (code, signal) => {
        resetTerminal()
        printCrashDiagnostics(code, signal)
        process.exit(signal ? 1 : (code || 0))
      })

      fallbackChild.on('error', (err) => {
        console.error('Failed to restart freebuff:', err.message)
        process.exit(1)
      })

      return new Promise(() => {})
    }
  }
}"#;

        // All-or-nothing: a half-applied patch would reference an undefined
        // variable at runtime, so require every anchor before touching the file.
        let anchors = match (insert_at, kill_at, term_at) {
            (Some(insert_at), Some(kill_at), Some(term_at)) if raw.contains(catch_marker) => {
                Some((insert_at, kill_at, term_at))
            }
            _ => None,
        };
        if let Some((insert_at, kill_at, term_at)) = anchors {
            raw.insert_str(insert_at, "  let portableUpdateKilledProcess = false\n");
            raw.insert_str(
                kill_at + kill_marker.len(),
                "            portableUpdateKilledProcess = true\n",
            );
            raw.insert_str(
                term_at + term_marker.len(),
                "          portableUpdateKilledProcess = true\n",
            );
            raw = raw.replacen(catch_marker, catch_replacement, 1);
            notes.push("freebuff update restart patched".to_string());
        } else {
            notes.push("freebuff 新版已重写更新逻辑，跳过更新重启补丁".to_string());
        }
    }

    fs::write(index_path, raw)?;

    Ok(Some(format!(
        "{}: {}",
        notes.join("; "),
        display_path(index_path),
    )))
}

fn archive_matches_installed_version(archive_name: &str, installed_version: &str) -> bool {
    let lower_archive = archive_name.to_ascii_lowercase();
    let tokens: Vec<&str> = installed_version
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter(|tok| tok.chars().any(|c| c.is_ascii_digit()) && tok.contains('.'))
        .collect();
    tokens.iter().any(|tok| {
        let stripped = tok.trim_start_matches('v');
        let core = stripped.split(".windows.").next().unwrap_or(stripped);
        !core.is_empty() && lower_archive.contains(&core.to_ascii_lowercase())
    })
}

fn install_archive_tool(
    app: &AppState,
    manifest: &Manifest,
    settings: &Settings,
    tool: &ToolDefinition,
    is_update: bool,
) -> Result<ToolCommandResult, AppError> {
    let network = manifest
        .network_modes
        .get(&settings.network_mode)
        .or_else(|| manifest.network_modes.get("global"))
        .ok_or_else(|| AppError::Message("未配置可用网络模式".to_string()))?;
    let url = tool
        .install
        .urls
        .get(&network.archive_source)
        .or_else(|| tool.install.urls.get("global"))
        .ok_or_else(|| AppError::Message(format!("{} 未配置下载地址", tool.name)))?;
    let archive_name = tool
        .install
        .archive_name
        .as_ref()
        .ok_or_else(|| AppError::Message(format!("{} 未配置归档文件名", tool.name)))?;

    if is_update {
        if let Ok(ver_output) = verify_installed_tool(app, tool) {
            let trimmed = ver_output.trim();
            if archive_matches_installed_version(archive_name, trimmed) {
                let output = format!(
                    "当前已安装版本（{}）已匹配清单目标归档 {}，跳过重复解压。",
                    trimmed, archive_name
                );
                persist_action_state(app, tool, true, Some(url.to_string()), &output)?;
                return Ok(ToolCommandResult {
                    tool_id: tool.id.clone(),
                    action: "update".to_string(),
                    success: true,
                    message: format!("{} 已是目标版本（{}）", tool.name, trimmed),
                    output,
                });
            }
        }
    }
    let download_path = app.path(&format!("cache/downloads/{}", archive_name));
    let staging = app.path(&format!("cache/extract/{}-staging", tool.id));
    fs::create_dir_all(download_path.parent().unwrap_or(&app.root))?;

    if !download_path.exists() {
        let mut download = Command::new("powershell.exe");
        download
            .arg("-NoProfile")
            .arg("-ExecutionPolicy")
            .arg("Bypass")
            .arg("-Command")
            .arg(format!(
                "$ProgressPreference = 'SilentlyContinue'; \
                 try {{ Invoke-WebRequest -Uri '{}' -OutFile '{}' \
                    -UseBasicParsing -TimeoutSec 120 -MaximumRedirection 5 }} \
                 catch {{ if (Test-Path '{}') {{ Remove-Item -LiteralPath '{}' -Force }} ; throw }}",
                escape_single_quote(url),
                escape_single_quote(&display_path(&download_path)),
                escape_single_quote(&display_path(&download_path)),
                escape_single_quote(&display_path(&download_path))
            ));
        let output = match run_command_with_timeout(download, DOWNLOAD_TIMEOUT) {
            Some(output) => output,
            None => {
                let _ = fs::remove_file(&download_path);
                let combined = format!("{} 下载超时，请检查网络后重试。", tool.name);
                persist_action_state(app, tool, false, Some(url.to_string()), &combined)?;
                return Ok(ToolCommandResult {
                    tool_id: tool.id.clone(),
                    action: "install".to_string(),
                    success: false,
                    message: format!("{} 下载超时", tool.name),
                    output: combined,
                });
            }
        };
        if !output.status.success() {
            // Drop any half-written file so a subsequent retry redownloads.
            let _ = fs::remove_file(&download_path);
            let combined = command_output(&output);
            persist_action_state(app, tool, false, Some(url.to_string()), &combined)?;
            return Ok(ToolCommandResult {
                tool_id: tool.id.clone(),
                action: "install".to_string(),
                success: false,
                message: format!("{} 下载失败", tool.name),
                output: combined,
            });
        }
    }
    if let Err(error) = verify_download_integrity(tool, &download_path) {
        let _ = fs::remove_file(&download_path);
        let combined = error.to_string();
        persist_action_state(app, tool, false, Some(url.to_string()), &combined)?;
        return Ok(ToolCommandResult {
            tool_id: tool.id.clone(),
            action: "install".to_string(),
            success: false,
            message: format!("{} 下载校验失败", tool.name),
            output: combined,
        });
    }

    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;

    let local_archive = prepare_local_archive_copy(&download_path, archive_name)?;
    let mut expand = Command::new("tar.exe");
    expand
        .arg("-xf")
        .arg(display_path(&local_archive))
        .arg("-C")
        .arg(display_path(&staging));
    let output = match run_command_with_timeout(expand, EXPAND_TIMEOUT) {
        Some(output) => output,
        None => {
            let _ = fs::remove_dir_all(&staging);
            let combined = format!(
                "{} 解压超时，请确认移动盘写入速度，或删除缓存后重试。",
                tool.name
            );
            persist_action_state(app, tool, false, Some(url.to_string()), &combined)?;
            return Ok(ToolCommandResult {
                tool_id: tool.id.clone(),
                action: "install".to_string(),
                success: false,
                message: format!("{} 解压超时", tool.name),
                output: combined,
            });
        }
    };
    let mut combined = command_output(&output);
    let success = output.status.success()
        || (tar_output_only_has_timestamp_warnings(&output) && directory_has_entries(&staging)?);
    if success && !output.status.success() {
        combined = format!(
            "{}\n\n已忽略 tar.exe 时间戳恢复警告；文件内容已解压完成。",
            combined
        );
    }
    if success {
        flatten_single_root(&staging)?;
        swap_staged_install_into_place(app, tool, &staging)?;
        if let Err(error) = verify_installed_tool(app, tool) {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&error.to_string());
            if let Err(rollback_error) = rollback_staged_install(app, tool) {
                combined.push_str(&format!("\n回滚失败：{}", rollback_error));
            }
            persist_action_state(app, tool, false, Some(url.to_string()), &combined)?;
            return Ok(ToolCommandResult {
                tool_id: tool.id.clone(),
                action: "install".to_string(),
                success: false,
                message: format!("{} 安装后验证失败", tool.name),
                output: combined,
            });
        }
        commit_staged_install(app, tool)?;
    } else {
        let _ = fs::remove_dir_all(&staging);
    }
    persist_action_state(app, tool, success, Some(url.to_string()), &combined)?;

    Ok(ToolCommandResult {
        tool_id: tool.id.clone(),
        action: "install".to_string(),
        success,
        message: if success {
            format!("{} 已安装", tool.name)
        } else {
            format!("{} 解压失败", tool.name)
        },
        output: combined,
    })
}

fn try_native_antigravity_update(
    app: &AppState,
    tool: &ToolDefinition,
    staging: &Path,
) -> Option<Result<(bool, String, String), AppError>> {
    let is_agy = tool.id == "antigravity"
        || tool
            .bin_paths
            .iter()
            .any(|p| p.eq_ignore_ascii_case("agy.exe"));
    if !is_agy {
        return None;
    }
    let current_root = resolve_tool_root(app, tool);
    let current_exe = current_root.join("agy.exe");
    if !current_exe.is_file() {
        return None;
    }

    let staged_exe = staging.join("agy.exe");
    if fs::copy(&current_exe, &staged_exe).is_err() {
        return None;
    }

    let before_ver = verify_tool_at_root(app, tool, staging, POST_DEPLOY_VERIFY_TIMEOUT)
        .ok()
        .map(|s| s.trim().to_string())?;

    let mut update_cmd = Command::new(&staged_exe);
    update_cmd.arg("update").current_dir(staging);
    apply_portable_env(app, &mut update_cmd);
    // Explicitly allow `agy.exe update` to run while keeping TEMP on local SSD.
    update_cmd.env_remove("AGY_CLI_DISABLE_AUTO_UPDATE");
    let host_temp = display_path(&env::temp_dir());
    update_cmd.env("TEMP", &host_temp).env("TMP", &host_temp);
    prepend_portable_paths(app, &mut update_cmd);

    let output = run_command_with_timeout(update_cmd, SCRIPT_INSTALL_TIMEOUT)?;
    if !output.status.success() {
        return None;
    }
    let update_out = command_output(&output);
    let after_ver = verify_tool_at_root(app, tool, staging, POST_DEPLOY_VERIFY_TIMEOUT)
        .ok()
        .map(|s| s.trim().to_string())?;

    let already_latest = before_ver == after_ver;
    Some(Ok((already_latest, after_ver, update_out)))
}

fn install_powershell_script_tool(
    app: &AppState,
    tool: &ToolDefinition,
    is_update: bool,
) -> Result<ToolCommandResult, AppError> {
    let script_url = tool
        .install
        .script_url
        .as_ref()
        .ok_or_else(|| AppError::Message(format!("{} 未配置安装脚本地址", tool.name)))?;
    let staging = create_host_staging_dir(tool, "script-staging")?;
    let script_path = staging.join("install.ps1");

    let mut combined = String::new();
    let mut updated_via_native = false;
    if is_update {
        if let Some(Ok((already_latest, version, native_output))) =
            try_native_antigravity_update(app, tool, &staging)
        {
            if already_latest && verify_installed_tool(app, tool).is_ok() {
                let _ = remove_dir_all_retry(&staging);
                let out = if native_output.trim().is_empty() {
                    format!("当前版本 {} 已是最新，跳过重复部署。", version)
                } else {
                    native_output
                };
                persist_action_state(app, tool, true, Some(script_url.to_string()), &out)?;
                return Ok(ToolCommandResult {
                    tool_id: tool.id.clone(),
                    action: "update".to_string(),
                    success: true,
                    message: format!("{} 已是最新版本（{}）", tool.name, version),
                    output: out,
                });
            }
            combined = native_output;
            updated_via_native = true;
        }
    }

    if !updated_via_native {
        // Download the PowerShell script
        let mut download = Command::new("powershell.exe");
        download
            .arg("-NoProfile")
            .arg("-ExecutionPolicy")
            .arg("Bypass")
            .arg("-Command")
            .arg(format!(
                "$ProgressPreference = 'SilentlyContinue'; \
                 try {{ Invoke-WebRequest -Uri '{}' -OutFile '{}' \
                    -UseBasicParsing -TimeoutSec 120 -MaximumRedirection 5 }} \
                 catch {{ if (Test-Path '{}') {{ Remove-Item -LiteralPath '{}' -Force }} ; throw }}",
                escape_single_quote(script_url),
                escape_single_quote(&display_path(&script_path)),
                escape_single_quote(&display_path(&script_path)),
                escape_single_quote(&display_path(&script_path))
            ));
        let download_output = match run_command_with_timeout(download, DOWNLOAD_TIMEOUT) {
            Some(output) => output,
            None => {
                let _ = remove_dir_all_retry(&staging);
                let combined = format!("{} 脚本下载超时，请检查网络后重试。", tool.name);
                persist_action_state(app, tool, false, Some(script_url.to_string()), &combined)?;
                return Ok(ToolCommandResult {
                    tool_id: tool.id.clone(),
                    action: "install".to_string(),
                    success: false,
                    message: format!("{} 脚本下载超时", tool.name),
                    output: combined,
                });
            }
        };
        if !download_output.status.success() {
            let _ = remove_dir_all_retry(&staging);
            let combined = command_output(&download_output);
            persist_action_state(app, tool, false, Some(script_url.to_string()), &combined)?;
            return Ok(ToolCommandResult {
                tool_id: tool.id.clone(),
                action: "install".to_string(),
                success: false,
                message: format!("{} 脚本下载失败", tool.name),
                output: combined,
            });
        }
        if let Err(error) = verify_download_integrity(tool, &script_path) {
            let _ = remove_dir_all_retry(&staging);
            let combined = error.to_string();
            persist_action_state(app, tool, false, Some(script_url.to_string()), &combined)?;
            return Ok(ToolCommandResult {
                tool_id: tool.id.clone(),
                action: "install".to_string(),
                success: false,
                message: format!("{} 脚本校验失败", tool.name),
                output: combined,
            });
        }

        // Install into host-local staging first. Both the destination and TEMP
        // stay off the removable drive until the binary has passed its first
        // version probe.
        let mut run = Command::new("powershell.exe");
        run.arg("-NoProfile")
            .arg("-ExecutionPolicy")
            .arg("Bypass")
            .arg("-File")
            .arg(display_path(&script_path))
            .arg("--dir")
            .arg(display_path(&staging));
        for arg in &tool.install.script_args {
            run.arg(arg);
        }

        apply_portable_env(app, &mut run);
        let host_temp = display_path(&env::temp_dir());
        run.env("TEMP", &host_temp).env("TMP", &host_temp);

        let run_output = match run_command_with_timeout(run, SCRIPT_INSTALL_TIMEOUT) {
            Some(output) => output,
            None => {
                let _ = remove_dir_all_retry(&staging);
                let combined = format!("{} 安装脚本执行超时，请检查脚本源后重试。", tool.name);
                persist_action_state(app, tool, false, Some(script_url.to_string()), &combined)?;
                return Ok(ToolCommandResult {
                    tool_id: tool.id.clone(),
                    action: "install".to_string(),
                    success: false,
                    message: format!("{} 安装脚本执行超时", tool.name),
                    output: combined,
                });
            }
        };
        combined = command_output(&run_output);

        // The installer script itself is not part of the deployed tool tree.
        let _ = fs::remove_file(&script_path);

        if !run_output.status.success() {
            let _ = remove_dir_all_retry(&staging);
            persist_action_state(app, tool, false, Some(script_url.to_string()), &combined)?;
            return Ok(ToolCommandResult {
                tool_id: tool.id.clone(),
                action: "install".to_string(),
                success: false,
                message: format!("{} 安装脚本执行失败", tool.name),
                output: combined,
            });
        }

        if let Err(error) = verify_tool_at_root(app, tool, &staging, POST_DEPLOY_VERIFY_TIMEOUT) {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&format!("本机 staging 验证失败：{}", error));
            let _ = remove_dir_all_retry(&staging);
            persist_action_state(app, tool, false, Some(script_url.to_string()), &combined)?;
            return Ok(ToolCommandResult {
                tool_id: tool.id.clone(),
                action: "install".to_string(),
                success: false,
                message: format!("{} 安装后验证失败", tool.name),
                output: combined,
            });
        }
    }

    if let Err(error) = swap_staged_install_into_place(app, tool, &staging) {
        let _ = remove_dir_all_retry(&staging);
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&format!("部署到便携盘失败：{}", error));
        persist_action_state(app, tool, false, Some(script_url.to_string()), &combined)?;
        return Ok(ToolCommandResult {
            tool_id: tool.id.clone(),
            action: "install".to_string(),
            success: false,
            message: format!("{} 部署失败", tool.name),
            output: combined,
        });
    }

    let mut local_run = false;
    let mut prepared_cache = None;
    if let Err(error) = verify_installed_tool(app, tool) {
        let mut detail = error.to_string();
        if looks_like_portable_binary_crash(&detail) && staging.exists() {
            match prepare_local_run_cache(app, tool, Some(&staging)).and_then(|cache| {
                if let Err(error) =
                    verify_tool_at_root(app, tool, &cache, POST_DEPLOY_VERIFY_TIMEOUT)
                {
                    let _ = remove_dir_all_retry(&cache);
                    return Err(error);
                }
                Ok(cache)
            }) {
                Ok(cache) => {
                    local_run = true;
                    if !combined.is_empty() {
                        combined.push('\n');
                    }
                    combined.push_str(&format!(
                        "{} 的便携盘副本无法可靠运行，已启用本机 SSD 运行缓存：{}",
                        tool.name,
                        display_path(&host_run_cache_dir(&tool.id))
                    ));
                    prepared_cache = Some(cache);
                }
                Err(cache_error) => {
                    detail.push_str(&format!("\n本机运行缓存验证也失败：{}", cache_error));
                }
            }
        }

        if !local_run {
            if let Err(rollback_error) = rollback_staged_install(app, tool) {
                detail.push_str(&format!("\n回滚失败：{}", rollback_error));
            }
            if staging.exists() {
                let _ = remove_dir_all_retry(&staging);
            }
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&detail);
            persist_action_state(app, tool, false, Some(script_url.to_string()), &combined)?;
            return Ok(ToolCommandResult {
                tool_id: tool.id.clone(),
                action: "install".to_string(),
                success: false,
                message: format!("{} 安装后验证失败", tool.name),
                output: combined,
            });
        }
    }

    commit_install_with_cache(app, tool, prepared_cache.as_deref())?;
    if staging.exists() {
        let _ = remove_dir_all_retry(&staging);
    }
    persist_action_state(app, tool, true, Some(script_url.to_string()), &combined)?;

    Ok(ToolCommandResult {
        tool_id: tool.id.clone(),
        action: "install".to_string(),
        success: true,
        message: if local_run {
            format!("{} 已安装（本机运行缓存模式）", tool.name)
        } else {
            format!("{} 已安装并验证可运行", tool.name)
        },
        output: combined,
    })
}

fn uninstall_tool(app: &AppState, tool: &ToolDefinition) -> Result<ToolCommandResult, AppError> {
    let destination = app.path(&tool.base_path);
    if destination.exists() {
        remove_dir_all_retry(&destination)?;
    }
    unregister_local_run_tool(app, &tool.id);

    update_state(app, |state| {
        state.tools.remove(&tool.id);
    })?;

    Ok(ToolCommandResult {
        tool_id: tool.id.clone(),
        action: "uninstall".to_string(),
        success: true,
        message: format!("{} 已卸载", tool.name),
        output: String::new(),
    })
}

fn verify_npm_bin_target_exists(base: &Path, tool: &ToolDefinition) -> Result<(), String> {
    let Some(package_spec) = tool.package_name.as_deref() else {
        return Ok(());
    };
    let Ok(package_name) = npm_package_name(package_spec) else {
        return Ok(());
    };
    let pkg_dir = base.join("node_modules").join(&package_name);
    let pkg_json = pkg_dir.join("package.json");
    let Ok(raw) = fs::read_to_string(&pkg_json) else {
        return Ok(());
    };
    let Ok(metadata) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(());
    };
    let preferred = tool
        .host_version_command
        .first()
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty());
    let target_rel = match metadata.get("bin") {
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        Some(serde_json::Value::Object(map)) => preferred
            .and_then(|key| map.get(key).and_then(|v| v.as_str()))
            .or_else(|| {
                if map.len() == 1 {
                    map.values().next().and_then(|v| v.as_str())
                } else {
                    None
                }
            }),
        _ => None,
    };
    if let Some(rel) = target_rel {
        let target_path = pkg_dir.join(rel.replace('/', "\\"));
        if !target_path.is_file() {
            return Err(format!(
                "{} 缺少核心入口文件（{}），请重新安装或更新修复",
                tool.name, rel
            ));
        }
    }
    Ok(())
}

fn tool_view(
    app: &AppState,
    tool: &ToolDefinition,
    state: &mut ToolStateFile,
    force: bool,
) -> Result<ToolView, AppError> {
    let base = app.path(&tool.base_path);
    let bundle_meta = load_portable_bundle_meta(&base);
    let launch = if bundle_meta.is_some() {
        Some(base.join(PORTABLE_BUNDLE_ARCHIVE))
    } else {
        find_existing_path(&base, &tool.bin_paths)
    };
    let mut status = if launch.is_some() {
        ToolStatus::Ready
    } else if base.exists() {
        ToolStatus::Partial
    } else {
        ToolStatus::Missing
    };
    let mut persisted = state.tools.get(&tool.id).cloned().unwrap_or_default();
    let mut current_error = None;
    if tool.id == "node" && status == ToolStatus::Ready {
        if let Err(error) = validate_portable_npm(app) {
            status = ToolStatus::Partial;
            current_error = Some(error.chars().take(2000).collect());
        } else {
            persisted.last_error = None;
        }
    } else if status == ToolStatus::Ready
        && bundle_meta.is_none()
        && tool.install.install_type == InstallType::Npm
    {
        if let Err(error) = verify_npm_bin_target_exists(&base, tool) {
            status = ToolStatus::Partial;
            current_error = Some(error);
        }
    }
    let detected_version = if status == ToolStatus::Ready {
        if force || persisted.installed_version.is_none() || persisted.last_error.is_some() {
            let detected = detect_version(app, tool);
            if detected.is_some() {
                persisted.installed_version = detected.clone();
                persisted.last_error = None;
            } else if force && !tool.version_command.is_empty() {
                status = ToolStatus::Partial;
                persisted.installed_version = None;
                current_error = Some(format!(
                    "{} 启动入口存在，但版本验证失败或超时：{}",
                    tool.name,
                    tool.version_command.join(" ")
                ));
            }
            detected.or_else(|| persisted.installed_version.clone())
        } else {
            persisted.installed_version.clone()
        }
    } else {
        None
    };
    if status != ToolStatus::Ready {
        if let Some(error) = current_error {
            persisted.last_error = Some(error);
        } else if status == ToolStatus::Partial {
            persisted.last_error = Some(incomplete_install_message(tool));
        } else if persisted.installed_version.is_some() || persisted.installed_at.is_some() {
            persisted.last_error = Some(format!("未找到安装目录：{}", display_path(&base)));
        }
        persisted.installed_version = None;
    }
    let host_version = if tool.host_version_command.is_empty() {
        None
    } else if force {
        // Only run host detection when explicitly requested (refresh/retry).
        // This avoids potential hangs from powershell.exe / where.exe on
        // the initial bootstrap, keeping first-launch fast and reliable.
        let detected = detect_host_version(tool);
        persisted.host_version = detected.clone();
        detected
    } else if persisted.host_version.is_some() {
        persisted.host_version.clone()
    } else {
        // Skip host detection on initial load; cached value will be
        // populated once the user triggers a refresh.
        None
    };
    let host_available = host_version.is_some();
    state.tools.insert(tool.id.clone(), persisted.clone());

    let local_run_cache = is_local_run_tool_def(app, tool);

    Ok(ToolView {
        id: tool.id.clone(),
        name: tool.name.clone(),
        kind: tool.kind.clone(),
        required: tool.required,
        status,
        installed_version: detected_version,
        wanted_version: persisted
            .wanted_version
            .or_else(|| tool.package_name.clone()),
        install_source: install_source(tool),
        base_path: display_path(&base),
        launch_path: launch.map(|path| display_path(&path)),
        host_available,
        host_version,
        local_run_cache,
        last_error: persisted.last_error,
    })
}

fn prepare_local_archive_copy(source: &Path, archive_name: &str) -> Result<PathBuf, AppError> {
    let local_dir = env::temp_dir().join("portable-ai-dev-kit").join("archives");
    fs::create_dir_all(&local_dir)?;
    let local_path = local_dir.join(archive_name);

    let should_copy = match (fs::metadata(source), fs::metadata(&local_path)) {
        (Ok(source_meta), Ok(local_meta)) => source_meta.len() != local_meta.len(),
        (Ok(_), Err(_)) => true,
        (Err(error), _) => return Err(error.into()),
    };

    if should_copy {
        fs::copy(source, &local_path)?;
    }

    Ok(local_path)
}

fn directory_has_entries(path: &Path) -> Result<bool, AppError> {
    Ok(fs::read_dir(path)?.next().is_some())
}

fn tar_output_only_has_timestamp_warnings(output: &std::process::Output) -> bool {
    if !String::from_utf8_lossy(&output.stdout).trim().is_empty() {
        return false;
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut saw_timestamp_warning = false;
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if line.contains("Can't restore time: Invalid argument") {
            saw_timestamp_warning = true;
        } else if line != "tar.exe: Error exit delayed from previous errors." {
            return false;
        }
    }
    saw_timestamp_warning
}

fn incomplete_install_message(tool: &ToolDefinition) -> String {
    if tool.bin_paths.is_empty() {
        format!("{} 安装目录存在，但未配置启动入口。", tool.name)
    } else {
        format!(
            "{} 安装目录存在，但未找到启动入口：{}",
            tool.name,
            tool.bin_paths.join(", ")
        )
    }
}

/// Spawn a command inside a Windows job object so the whole process tree can
/// still be terminated after the immediate parent has exited. Falling back to
/// a plain spawn keeps installations working if job creation is unavailable.
#[cfg(target_os = "windows")]
fn spawn_in_job(
    command: &mut Command,
) -> std::io::Result<(std::process::Child, Option<crate::process_job::ProcessJob>)> {
    match crate::process_job::ProcessJob::spawn(command) {
        Ok((child, job)) => Ok((child, Some(job))),
        Err(_) => Ok((command.spawn()?, None)),
    }
}

#[cfg(not(target_os = "windows"))]
fn spawn_in_job(command: &mut Command) -> std::io::Result<(std::process::Child, Option<()>)> {
    Ok((command.spawn()?, None))
}

/// Kill the spawned process and every descendant it created, even when the
/// immediate parent already exited.
#[cfg(target_os = "windows")]
fn terminate_tree(job: &Option<crate::process_job::ProcessJob>, child: &mut std::process::Child) {
    if let Some(job) = job {
        let _ = job.terminate();
        let _ = child.kill();
        return;
    }
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/T", "/PID", &child.id().to_string()])
        .output();
    let _ = child.kill();
}

#[cfg(not(target_os = "windows"))]
fn terminate_tree(_job: &Option<()>, _child: &mut std::process::Child) {}

fn run_command_with_timeout(
    mut command: Command,
    timeout: std::time::Duration,
) -> Option<std::process::Output> {
    operations::check().ok()?;
    use std::sync::{Arc, Mutex as StdMutex};
    use std::thread;

    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    let (mut child, job) = spawn_in_job(&mut command).ok()?;

    // Drain stdout/stderr concurrently to avoid the pipe-buffer-full deadlock.
    let stdout_buf: Arc<StdMutex<Vec<u8>>> = Arc::new(StdMutex::new(Vec::new()));
    let stderr_buf: Arc<StdMutex<Vec<u8>>> = Arc::new(StdMutex::new(Vec::new()));
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_thread = stdout_pipe.map({
        let buf = Arc::clone(&stdout_buf);
        move |mut pipe| {
            thread::spawn(move || {
                let local = read_pipe_capped(&mut pipe);
                if let Ok(mut guard) = buf.lock() {
                    guard.extend(local);
                }
            })
        }
    });
    let stderr_thread = stderr_pipe.map({
        let buf = Arc::clone(&stderr_buf);
        move |mut pipe| {
            thread::spawn(move || {
                let local = read_pipe_capped(&mut pipe);
                if let Ok(mut guard) = buf.lock() {
                    guard.extend(local);
                }
            })
        }
    });

    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout || operations::check().is_err() {
                    terminate_tree(&job, &mut child);
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => {
                terminate_tree(&job, &mut child);
                let _ = child.wait();
                break None;
            }
        }
    };

    // A descendant can inherit our pipes and keep them open long after the
    // parent exits. Drain within the remaining timeout so an inherited handle
    // can never turn a killed or timed-out command into a success.
    let status = status?;
    let deadline = start + timeout;
    let readers_finished = || {
        [&stdout_thread, &stderr_thread]
            .into_iter()
            .flatten()
            .all(|handle| handle.is_finished())
    };
    while !readers_finished() {
        if std::time::Instant::now() >= deadline || operations::check().is_err() {
            terminate_tree(&job, &mut child);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let drained = readers_finished();
    for handle in [stdout_thread, stderr_thread].into_iter().flatten() {
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
    drained.then(|| finish_output(status, &stdout_buf, &stderr_buf))
}

fn finish_output(
    status: std::process::ExitStatus,
    stdout_buf: &std::sync::Mutex<Vec<u8>>,
    stderr_buf: &std::sync::Mutex<Vec<u8>>,
) -> std::process::Output {
    std::process::Output {
        status,
        stdout: stdout_buf.lock().map(|g| g.clone()).unwrap_or_default(),
        stderr: stderr_buf.lock().map(|g| g.clone()).unwrap_or_default(),
    }
}

fn read_pipe_capped<R: Read>(pipe: &mut R) -> Vec<u8> {
    let mut out = Vec::new();
    let mut scratch = [0u8; 8192];
    loop {
        match pipe.read(&mut scratch) {
            Ok(0) => break,
            Ok(n) => {
                let remaining = MAX_COMMAND_OUTPUT_BYTES.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&scratch[..n.min(remaining)]);
                }
            }
            Err(_) => break,
        }
    }
    out
}

fn detect_version(app: &AppState, tool: &ToolDefinition) -> Option<String> {
    // Fast path: single-archive portable bundle stores exact version in metadata.
    if let Some(meta) = load_portable_bundle_meta(&app.path(&tool.base_path)) {
        return Some(meta.version);
    }

    // Fast path: if this tool has a package_name, try to read its package.json directly
    // (from the portable tree — that is the source of truth for installed version).
    if let Some(pkg_name) = &tool.package_name {
        if let Ok(name) = npm_package_name(pkg_name) {
            let pkg_json_path = app
                .path(&tool.base_path)
                .join("node_modules")
                .join(name)
                .join("package.json");
            if let Ok(content) = fs::read_to_string(&pkg_json_path) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(ver) = v.get("version").and_then(|v| v.as_str()) {
                        return Some(ver.to_string());
                    }
                }
            }
        }
    }

    if tool.version_command.is_empty() {
        return None;
    }
    let tool_root = resolve_tool_root(app, tool);
    let exe = tool_root.join(tool.version_command[0].replace('/', "\\"));
    if !exe.exists() {
        return None;
    }
    let mut command = Command::new(exe);
    for arg in tool.version_command.iter().skip(1) {
        command.arg(arg);
    }
    command.current_dir(&tool_root);
    apply_portable_env(app, &mut command);
    command
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
        .env("PORTABLE_AI_DISABLE_AUTO_UPDATE", "1");
    if freebuff_family_package(tool).is_some() {
        let bin_cache = display_path(&host_run_cache_dir(&format!("{}-bin", tool.id)));
        command.env("PORTABLE_AI_BIN_CACHE_DIR", bin_cache);
    }
    // Bun standalones are happier with TEMP on the host SSD.
    if is_local_run_tool(app, &tool.id) {
        let host_temp = display_path(&env::temp_dir());
        command.env("TEMP", &host_temp).env("TMP", &host_temp);
    }
    prepend_portable_paths(app, &mut command);
    // Standalone binaries like agy.exe (~190MB) can take several seconds to
    // cold-load from a slow USB flash volume; allow 15s before timing out.
    run_command_with_timeout(command, std::time::Duration::from_secs(15))
        .and_then(|output| {
            if output.status.success() {
                Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
            } else {
                None
            }
        })
        .filter(|value| !value.is_empty())
}

fn detect_host_version(tool: &ToolDefinition) -> Option<String> {
    if tool.host_version_command.is_empty() {
        return None;
    }

    let executable = &tool.host_version_command[0];
    // Resolve the absolute host path (bypassing any portable PATH) so the
    // version detection truly reflects the host machine's installation.
    let absolute = host_executable_path(executable)?;

    let mut command = Command::new(&absolute);
    for arg in tool.host_version_command.iter().skip(1) {
        command.arg(arg);
    }
    if let Some(system_path) = host_system_path() {
        command.env("PATH", system_path);
    }

    run_command_with_timeout(command, std::time::Duration::from_secs(3))
        .and_then(|output| {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                Some(if stdout.is_empty() { stderr } else { stdout })
            } else {
                None
            }
        })
        .filter(|value| !value.is_empty())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceTool {
    pub id: String,
    pub name: String,
    pub description: String,
    pub package_name: String,
    pub category: String,
    pub homepage: String,
    pub in_manifest: bool,
    pub installed: bool,
}

pub fn get_marketplace_tools(app: &AppState) -> Result<Vec<MarketplaceTool>, AppError> {
    let manifest = load_manifest(app)?;
    let marketplace = load_marketplace(app)?;

    let result_tools: Vec<MarketplaceTool> = marketplace
        .tools
        .into_iter()
        .map(|tool| {
            validate_marketplace_definition(&tool)?;
            Ok(tool)
        })
        .collect::<Result<Vec<_>, AppError>>()?
        .into_iter()
        .map(|tool| {
            let custom_id = format!("custom-{}", tool.id);
            let in_manifest = manifest.tools.iter().any(|t| t.id == tool.id)
                || manifest.tools.iter().any(|t| t.id == custom_id);
            let installed = manifest.tools.iter().any(|t| {
                let base = app.path(&t.base_path);
                (t.id == tool.id || t.id == custom_id)
                    && base.exists()
                    && (load_portable_bundle_meta(&base).is_some()
                        || t.bin_paths
                            .iter()
                            .any(|bin| base.join(bin.replace('/', "\\")).exists()))
            });
            MarketplaceTool {
                id: tool.id,
                name: tool.name,
                description: tool.description,
                package_name: tool.package_name,
                category: tool.category,
                homepage: tool.homepage,
                in_manifest,
                installed,
            }
        })
        .collect();

    Ok(result_tools)
}

pub fn install_marketplace_tool(
    app: &AppState,
    id: String,           // marketplace tool ID (e.g. "claude", "codebuff")
    name: String,         // display name (e.g. "Claude Code", "Codebuff")
    package_name: String, // npm package name
    timeout_secs: Option<u64>,
) -> Result<ToolCommandResult, AppError> {
    let _action_guard = ACTION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    bootstrap_kit(app)?;
    let manifest = load_manifest(app)?;
    let settings = load_settings(app)?;
    let timeout =
        marketplace_install_timeout(Some(timeout_secs.unwrap_or(settings.install_timeout)));

    let custom_tool_id = format!("custom-{}", id);

    // Check if tool is already in manifest (built-in like "claude", "codex", "antigravity")
    // or already added as a custom tool ("custom-<id>")
    if let Some(tool) = manifest
        .tools
        .iter()
        .find(|t| t.id == id || t.id == custom_tool_id)
    {
        return install_tool(app, &manifest, &settings, tool, timeout, false);
    }

    // Not in manifest, add as custom tool first, then install
    let new_tool_id = add_custom_tool_unlocked(
        app,
        name.clone(),
        "npm",
        Some(package_name.clone()),
        None,
        None,
    )?;

    let updated_manifest = load_manifest(app)?;
    if let Some(tool) = updated_manifest.tools.iter().find(|t| t.id == new_tool_id) {
        return install_tool(app, &updated_manifest, &settings, tool, timeout, false);
    }

    Err(AppError::Message(format!(
        "添加工具「{}」后无法找到其定义",
        name
    )))
}

fn marketplace_install_timeout(timeout_secs: Option<u64>) -> std::time::Duration {
    timeout_secs
        .map(|seconds| std::time::Duration::from_secs(seconds.clamp(60, 3600)))
        .unwrap_or(NPM_INSTALL_TIMEOUT)
}

fn host_executable_path(executable: &str) -> Option<String> {
    // Detect on the host machine's PATH by reading the canonical "Path" value
    // from the registry/system rather than the (possibly portable-augmented)
    // process environment, then run where.exe with that PATH.
    let mut cmd = Command::new("where.exe");
    cmd.arg(executable);
    if let Some(system_path) = host_system_path() {
        cmd.env("PATH", system_path);
    }
    run_command_with_timeout(cmd, std::time::Duration::from_secs(5))
        .and_then(|output| {
            if output.status.success() {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .next()
                    .map(|line| line.trim().to_string())
            } else {
                None
            }
        })
        .filter(|value| !value.is_empty())
}

fn host_system_path() -> Option<String> {
    if let Ok(guard) = HOST_PATH_CACHE.lock() {
        if let Some((captured_at, cached)) = guard.as_ref() {
            if captured_at.elapsed() < HOST_PATH_CACHE_TTL {
                return cached.clone();
            }
        }
    }

    // PowerShell to read the Machine + User PATH (i.e. the host's PATH as seen
    // by a freshly spawned cmd window), so portable PATH prepends do not leak.
    let mut command = Command::new("powershell.exe");
    command
        .arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-Command")
        .arg(
            "[Environment]::GetEnvironmentVariable('Path','Machine') + ';' + \
             [Environment]::GetEnvironmentVariable('Path','User')",
        );
    let resolved =
        run_command_with_timeout(command, std::time::Duration::from_secs(5)).and_then(|output| {
            if !output.status.success() {
                return None;
            }
            let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if value.is_empty() || value == ";" {
                None
            } else {
                Some(value)
            }
        });

    if let Ok(mut guard) = HOST_PATH_CACHE.lock() {
        *guard = Some((std::time::Instant::now(), resolved.clone()));
    }
    resolved
}
const CUSTOM_TOOLS_PATH: &str = "config/custom-tools.json";

fn load_manifest(app: &AppState) -> Result<Manifest, AppError> {
    let raw = fs::read_to_string(app.path(MANIFEST_PATH))?;
    let mut manifest: Manifest = serde_json::from_str(&raw)?;

    let custom_path = app.path(CUSTOM_TOOLS_PATH);
    if custom_path.exists() {
        match fs::read_to_string(&custom_path) {
            Ok(custom_raw) => match serde_json::from_str::<CustomToolsFile>(&custom_raw) {
                Ok(custom_file) => manifest.tools.extend(custom_file.tools),
                Err(error) => {
                    eprintln!(
                        "warning: 无法解析 {}: {}; 将忽略自定义工具列表",
                        display_path(&custom_path),
                        error
                    );
                    let backup = custom_path.with_extension("json.corrupt");
                    let _ = fs::copy(&custom_path, &backup);
                }
            },
            Err(error) => {
                eprintln!(
                    "warning: 无法读取 {}: {}",
                    display_path(&custom_path),
                    error
                );
            }
        }
    }

    for tool in &mut manifest.tools {
        apply_npm_tool_aliases(tool);
        validate_tool_definition(tool)?;
    }

    Ok(manifest)
}

fn apply_npm_tool_aliases(tool: &mut ToolDefinition) {
    let Some(package_name) = tool.package_name.as_deref() else {
        return;
    };
    if is_qoder_package_alias(package_name) {
        tool.package_name = Some("@qoder-ai/qodercli".to_string());
        let bin_path = "node_modules/.bin/qodercli.cmd".to_string();
        tool.version_command = vec![bin_path.clone(), "--version".to_string()];
        tool.host_version_command = vec!["qodercli".to_string(), "--version".to_string()];
        tool.bin_paths = vec![bin_path.clone()];
        tool.run_command = vec![bin_path.clone()];
        tool.login_command = vec![bin_path];
    }
}

fn is_qoder_package_alias(package_name: &str) -> bool {
    matches!(
        package_name.trim().to_ascii_lowercase().as_str(),
        "qoder" | "qoder@latest" | "@qoder-ai/qodercli" | "@qoder-ai/qodercli@latest"
    )
}

fn validate_tool_definition(tool: &ToolDefinition) -> Result<(), AppError> {
    validate_relative_path(&tool.base_path, &format!("{} basePath", tool.id))?;
    for value in &tool.bin_paths {
        validate_relative_path(value, &format!("{} binPath", tool.id))?;
    }
    validate_command_entry(&tool.version_command, &tool.id, "versionCommand")?;
    validate_command_entry(&tool.run_command, &tool.id, "runCommand")?;
    validate_command_entry(&tool.login_command, &tool.id, "loginCommand")?;
    if let Some(archive_name) = &tool.install.archive_name {
        validate_file_name(archive_name, &format!("{} archiveName", tool.id))?;
    }
    for url in tool.install.urls.values() {
        validate_http_url(url, "archive url")?;
    }
    if let Some(script_url) = &tool.install.script_url {
        validate_script_url(script_url)?;
    }
    for arg in &tool.install.script_args {
        validate_script_arg(arg, &format!("{} scriptArg", tool.id))?;
    }
    if let Some(sha256) = &tool.install.sha256 {
        validate_sha256_hex(sha256, &format!("{} sha256", tool.id))?;
    }
    Ok(())
}

fn validate_command_entry(command: &[String], tool_id: &str, field: &str) -> Result<(), AppError> {
    if let Some(entry) = command.first() {
        validate_relative_path(entry, &format!("{} {}", tool_id, field))?;
    }
    Ok(())
}

fn validate_relative_path(value: &str, label: &str) -> Result<String, AppError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AppError::Message(format!("{} 不能为空", label)));
    }
    let candidate = PathBuf::from(trimmed);
    if candidate.is_absolute() {
        return Err(AppError::Message(format!("{} 不能是绝对路径", label)));
    }
    if candidate.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(AppError::Message(format!(
            "{} 不能包含上级目录或根路径组件",
            label
        )));
    }
    Ok(trimmed.replace('\\', "/"))
}

fn validate_file_name(value: &str, label: &str) -> Result<(), AppError> {
    let normalized = validate_relative_path(value, label)?;
    if normalized.contains('/') {
        return Err(AppError::Message(format!("{} 只能是文件名", label)));
    }
    Ok(())
}

fn validate_http_url(value: &str, label: &str) -> Result<(), AppError> {
    let lower = value.trim().to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        Ok(())
    } else {
        Err(AppError::Message(format!("{} 必须使用 http(s) URL", label)))
    }
}

fn validate_script_url(value: &str) -> Result<(), AppError> {
    let lower = value.trim().to_ascii_lowercase();
    let is_local_http =
        lower.starts_with("http://localhost") || lower.starts_with("http://127.0.0.1");
    if lower.starts_with("https://") || is_local_http {
        Ok(())
    } else {
        Err(AppError::Message(
            "脚本 URL 必须使用 HTTPS（仅 localhost / 127.0.0.1 允许 HTTP）".to_string(),
        ))
    }
}

fn validate_script_arg(value: &str, label: &str) -> Result<(), AppError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err(AppError::Message(format!(
            "{} 不能为空或包含控制字符",
            label
        )));
    }
    Ok(())
}

fn validate_sha256_hex(value: &str, label: &str) -> Result<(), AppError> {
    let trimmed = value.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Message(format!(
            "{} 必须是 64 位十六进制 SHA-256",
            label
        )));
    }
    Ok(())
}

fn load_marketplace(app: &AppState) -> Result<MarketplaceFile, AppError> {
    let path = app.path(MARKETPLACE_PATH);
    if !path.exists() {
        return Ok(serde_json::from_str::<MarketplaceFile>(
            DEFAULT_MARKETPLACE_JSON,
        )?);
    }
    let raw = fs::read_to_string(path)?;
    Ok(serde_json::from_str::<MarketplaceFile>(&raw)?)
}

fn validate_marketplace_file(app: &AppState) -> Result<(), AppError> {
    let path = app.path(MARKETPLACE_PATH);
    if !path.exists() {
        return Ok(());
    }
    let marketplace = load_marketplace(app)?;
    for tool in marketplace.tools {
        validate_marketplace_definition(&tool)?;
    }
    Ok(())
}

fn validate_marketplace_definition(tool: &MarketplaceDefinition) -> Result<(), AppError> {
    if tool.id.trim().is_empty() {
        return Err(AppError::Message("工具市场配置包含空 id".to_string()));
    }
    if tool.name.trim().is_empty() {
        return Err(AppError::Message(format!(
            "工具市场配置 {} 缺少名称",
            tool.id
        )));
    }
    if tool.package_name.trim().is_empty() {
        return Err(AppError::Message(format!(
            "工具市场配置 {} 缺少 packageName",
            tool.id
        )));
    }
    if tool.homepage.trim().is_empty() {
        return Err(AppError::Message(format!(
            "工具市场配置 {} 缺少 homepage",
            tool.id
        )));
    }
    validate_http_url(&tool.homepage, "homepage")
}

pub fn load_settings(app: &AppState) -> Result<Settings, AppError> {
    let path = app.path(SETTINGS_PATH);
    if !path.exists() {
        return Ok(Settings::default());
    }
    let mut settings: Settings = serde_json::from_str(&fs::read_to_string(path)?)?;
    settings.workspace_path = sanitize_relative_path(&settings.workspace_path, "workspace");
    settings.install_timeout = settings.install_timeout.clamp(60, 3600);
    Ok(settings)
}

pub fn save_settings(
    app: &AppState,
    network_mode: &str,
    workspace_path: &str,
    auto_open_workspace: bool,
    install_timeout: u64,
) -> Result<(), AppError> {
    let _action_guard = ACTION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let manifest = load_manifest(app)?;
    let settings_path = sanitize_workspace_path(app, workspace_path, "workspace");
    if !manifest.network_modes.contains_key(network_mode) {
        return Err(AppError::Message(format!("未知网络模式：{}", network_mode)));
    }
    let settings = Settings {
        network_mode: network_mode.to_string(),
        workspace_path: settings_path.clone(),
        auto_open_workspace,
        install_timeout: install_timeout.clamp(60, 3600),
    };
    let path = app.path(SETTINGS_PATH);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir_all(app.path(&settings_path))?;
    let serialized = serde_json::to_string_pretty(&settings)?;
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, serialized)?;
    fs::rename(temp, path)?;
    Ok(())
}

fn sanitize_relative_path(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    let candidate = PathBuf::from(trimmed);
    if candidate.is_absolute() || trimmed.contains("..") {
        return fallback.to_string();
    }
    trimmed.replace('\\', "/")
}

fn sanitize_workspace_path(app: &AppState, value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }

    let candidate = PathBuf::from(trimmed);
    if candidate.is_absolute() {
        if let Ok(relative) = candidate.strip_prefix(&app.root) {
            let relative = relative.to_string_lossy().replace('\\', "/");
            return sanitize_relative_path(&relative, fallback);
        }
        return fallback.to_string();
    }

    sanitize_relative_path(trimmed, fallback)
}

fn load_state(app: &AppState) -> Result<ToolStateFile, AppError> {
    let _guard = STATE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    load_state_unlocked(app)
}

fn load_state_unlocked(app: &AppState) -> Result<ToolStateFile, AppError> {
    let path = app.path(STATE_PATH);
    if !path.exists() {
        return Ok(ToolStateFile::default());
    }
    let raw = fs::read_to_string(&path)?;
    if raw.trim().is_empty() {
        let _ = fs::remove_file(&path);
        return Ok(ToolStateFile::default());
    }
    match serde_json::from_str(&raw) {
        Ok(state) => Ok(state),
        Err(_) => {
            // Corrupted state file from prior crash; reset rather than blocking app startup.
            let _ = fs::remove_file(&path);
            Ok(ToolStateFile::default())
        }
    }
}

#[cfg(test)]
fn save_state(app: &AppState, state: &ToolStateFile) -> Result<(), AppError> {
    let _guard = STATE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    save_state_unlocked(app, state)
}

fn save_state_unlocked(app: &AppState, state: &ToolStateFile) -> Result<(), AppError> {
    let state_dir = app.path("state");
    fs::create_dir_all(&state_dir)?;
    let final_path = app.path(STATE_PATH);
    let temp_path = state_dir.join("tool-state.json.tmp");
    let serialized = serde_json::to_string_pretty(state)?;
    fs::write(&temp_path, serialized)?;
    // fs::rename on Windows uses MoveFileExW with MOVEFILE_REPLACE_EXISTING,
    // so we don't need (and shouldn't do) a separate exists/remove step —
    // that creates a TOCTOU window where readers see no file.
    fs::rename(&temp_path, &final_path)?;
    Ok(())
}

fn persist_action_state(
    app: &AppState,
    tool: &ToolDefinition,
    success: bool,
    source: Option<String>,
    output: &str,
) -> Result<(), AppError> {
    let now = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "unknown".to_string());
    let version = if success {
        operations::without_cancellation(|| detect_version(app, tool))
    } else {
        None
    };
    update_state(app, |state| {
        let entry = state.tools.entry(tool.id.clone()).or_default();
        entry.source = source;
        entry.wanted_version = tool.package_name.clone();
        entry.updated_at = Some(now.clone());
        if success {
            entry.installed_at = entry.installed_at.clone().or(Some(now));
            entry.installed_version = version;
            entry.last_error = None;
        } else {
            entry.last_error = Some(output.chars().take(2000).collect());
        }
    })
}

fn update_state(app: &AppState, update: impl FnOnce(&mut ToolStateFile)) -> Result<(), AppError> {
    let _guard = STATE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut state = load_state_unlocked(app)?;
    update(&mut state);
    save_state_unlocked(app, &state)
}

fn save_probe_state(
    app: &AppState,
    original: &ToolStateFile,
    probed: &ToolStateFile,
) -> Result<(), AppError> {
    update_state(app, |latest| {
        for (id, result) in &probed.tools {
            // A concurrent install/uninstall owns any changed entry. Never
            // overwrite it with the snapshot taken before the probe ran.
            if latest.tools.get(id) == original.tools.get(id) {
                latest.tools.insert(id.clone(), result.clone());
            }
        }
    })
}

fn verify_download_integrity(tool: &ToolDefinition, path: &Path) -> Result<(), AppError> {
    let Some(expected) = tool.install.sha256.as_deref() else {
        return Ok(());
    };
    let actual = file_sha256(path)?;
    if actual.eq_ignore_ascii_case(expected.trim()) {
        return Ok(());
    }
    Err(AppError::Message(format!(
        "{} 下载文件 SHA-256 不匹配：expected={}, actual={}",
        tool.name,
        expected.trim(),
        actual
    )))
}

fn file_sha256(path: &Path) -> Result<String, AppError> {
    let mut command = Command::new("powershell.exe");
    command
        .arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-Command")
        .arg(format!(
            "$stream = [System.IO.File]::OpenRead('{}'); \
             try {{ \
               $sha = [System.Security.Cryptography.SHA256]::Create(); \
               [System.BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '') \
             }} finally {{ $stream.Dispose() }}",
            escape_single_quote(&display_path(path))
        ));
    let output = run_command_with_timeout(command, std::time::Duration::from_secs(30))
        .ok_or_else(|| AppError::Message("SHA-256 校验超时".to_string()))?;
    if !output.status.success() {
        return Err(AppError::Message(format!(
            "SHA-256 校验失败：{}",
            command_output(&output)
        )));
    }
    let hash = String::from_utf8_lossy(&output.stdout).trim().to_string();
    validate_sha256_hex(&hash, "实际 SHA-256")?;
    Ok(hash.to_ascii_lowercase())
}

fn find_tool<'a>(manifest: &'a Manifest, tool_id: &str) -> Result<&'a ToolDefinition, AppError> {
    manifest
        .tools
        .iter()
        .find(|tool| tool.id == tool_id)
        .ok_or_else(|| AppError::Message(format!("未知工具：{}", tool_id)))
}

fn resolve_registry(app: &AppState, settings: &Settings) -> Result<String, AppError> {
    let manifest = load_manifest(app)?;
    Ok(manifest
        .network_modes
        .get(&settings.network_mode)
        .or_else(|| manifest.network_modes.get("global"))
        .map(|mode| mode.npm_registry.clone())
        .unwrap_or_else(|| "https://registry.npmjs.org/".to_string()))
}

fn install_source(tool: &ToolDefinition) -> String {
    match tool.install.install_type {
        InstallType::Npm => tool
            .package_name
            .clone()
            .unwrap_or_else(|| "npm".to_string()),
        InstallType::Archive => tool
            .install
            .archive_name
            .clone()
            .unwrap_or_else(|| "archive".to_string()),
        InstallType::PowershellScript => tool
            .install
            .script_url
            .clone()
            .unwrap_or_else(|| "script".to_string()),
    }
}

fn find_existing_path<T: AsRef<str>>(base: &Path, relatives: &[T]) -> Option<PathBuf> {
    for relative in relatives {
        let direct = base.join(relative.as_ref().replace('/', "\\"));
        if direct.exists() {
            return Some(direct);
        }
        if let Ok(children) = fs::read_dir(base) {
            for child in children.flatten() {
                // Skip symlinks/junctions to avoid infinite loops and
                // accidentally resolving outside the portable tree (e.g.
                // Windows compatibility junctions like "Application Data" →
                // "AppData/Roaming").
                if child.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                    continue;
                }
                let nested = child.path().join(relative.as_ref().replace('/', "\\"));
                if nested.exists() {
                    return Some(nested);
                }
            }
        }
    }
    None
}

fn resolve_tool_relative(app: &AppState, tool: &ToolDefinition, relative: &str) -> PathBuf {
    resolve_tool_root(app, tool).join(relative.replace('/', "\\"))
}

fn normalize_path(path: PathBuf) -> Result<PathBuf, AppError> {
    if path.exists() {
        Ok(fs::canonicalize(path)?)
    } else {
        Ok(path)
    }
}

fn display_path(path: &Path) -> String {
    let raw = path.display().to_string();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    }
}

fn find_manifest_root(path: &Path) -> Option<PathBuf> {
    let mut current = path.to_path_buf();
    loop {
        if current.join(MANIFEST_PATH).exists() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

fn apply_portable_env(app: &AppState, command: &mut Command) {
    let home = display_path(&app.path("state/home"));
    let appdata = display_path(&app.path("state/appdata"));
    let localappdata = display_path(&app.path("state/localappdata"));
    let temp = display_path(&app.path("state/temp"));
    let _ = fs::create_dir_all(app.path("state/temp"));
    let npm_cache = display_path(&app.path("cache/npm"));
    let _ = fs::create_dir_all(app.path("cache/npm"));
    let npm_prefix = display_path(&app.path("apps/node"));

    command
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("APPDATA", &appdata)
        .env("LOCALAPPDATA", &localappdata)
        .env(
            "XDG_CONFIG_HOME",
            display_path(&app.path("state/xdg/config")),
        )
        .env("XDG_CACHE_HOME", display_path(&app.path("state/xdg/cache")))
        .env("XDG_STATE_HOME", display_path(&app.path("state/xdg/state")))
        .env("XDG_DATA_HOME", display_path(&app.path("state/xdg/data")))
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("NPM_CONFIG_CACHE", npm_cache)
        .env("NPM_CONFIG_PREFIX", npm_prefix);
}

fn prepend_path(command: &mut Command, path: &Path) {
    let original = env::var("PATH").unwrap_or_default();
    command.env("PATH", format!("{};{}", display_path(path), original));
}

fn prepend_portable_paths(app: &AppState, command: &mut Command) {
    let mut paths_to_prepend = Vec::new();
    let node_dir = app.path("apps/node");
    if node_dir.exists() {
        paths_to_prepend.push(node_dir);
    }
    let git_dir = app.path("apps/git");
    if git_dir.exists() {
        paths_to_prepend.push(git_dir.join("cmd"));
        paths_to_prepend.push(git_dir.join("bin"));
        paths_to_prepend.push(git_dir.join("mingw64\\bin"));
    }
    let original_path = env::var("PATH").unwrap_or_default();
    let mut new_path_parts = Vec::new();
    for p in paths_to_prepend {
        new_path_parts.push(display_path(&p));
    }
    if !original_path.is_empty() {
        new_path_parts.push(original_path);
    }
    command.env("PATH", new_path_parts.join(";"));
}

fn command_output(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut combined = format!("{}{}", stdout, stderr);
    if output.stdout.len() >= MAX_COMMAND_OUTPUT_BYTES
        || output.stderr.len() >= MAX_COMMAND_OUTPUT_BYTES
    {
        combined.push_str("\n[output truncated]\n");
    }
    strip_terminal_escapes(&combined).trim().to_string()
}

/// Remove ANSI escape sequences and stray carriage returns from captured
/// child process output so the log panel renders cleanly. npm and cargo emit
/// CSI color codes plus `\r`-based progress redraws that show up as mojibake
/// in a `<pre>` element.
fn strip_terminal_escapes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    // CSI: ESC [ <params> <final 0x40..=0x7E>
                    i += 2;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    // OSC: ESC ] <data> (BEL | ESC \)
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    // Other two-byte ESC sequences — drop both bytes.
                    i += 2;
                }
            }
        } else if b == b'\r' {
            // Progress-bar redraws use lone \r; \r\n becomes \n.
            i += 1;
        } else {
            out.push(b);
            i += 1;
        }
    }
    // ESC (0x1b) and \r (0x0d) are not valid UTF-8 continuation or leading
    // bytes, so skipping them preserves multibyte char boundaries.
    String::from_utf8_lossy(&out).into_owned()
}

fn quote_cmd_arg(input: &str) -> String {
    // cmd.exe metacharacters that need protection when an argument is
    // splatted into a .bat file.
    const CMD_META: &[char] = &[
        ' ', '\t', '"', '&', '|', '<', '>', '^', '(', ')', '%', '!', ';', ',', '`',
    ];
    if input.is_empty() {
        return "\"\"".to_string();
    }
    if input.chars().any(|c| CMD_META.contains(&c)) {
        let escaped = input
            .replace('%', "%%")
            .replace('!', "^!")
            .replace('"', "\\\"");
        return format!("\"{}\"", escaped);
    }
    input.to_string()
}

fn action_log_prefix(purpose: &str) -> &'static str {
    match purpose {
        "登录" => "login",
        _ => "launch",
    }
}

fn escape_single_quote(input: &str) -> String {
    input.replace('\'', "''")
}

fn flatten_single_root(destination: &Path) -> Result<(), AppError> {
    let entries = fs::read_dir(destination)?
        .flatten()
        .filter(|entry| entry.file_name() != ".keep")
        .collect::<Vec<_>>();
    if entries.len() != 1 || !entries[0].path().is_dir() {
        return Ok(());
    }

    let nested = entries[0].path();
    let canonical_destination =
        fs::canonicalize(destination).unwrap_or_else(|_| destination.to_path_buf());
    let canonical_nested = fs::canonicalize(&nested).unwrap_or_else(|_| nested.clone());
    if !canonical_nested.starts_with(&canonical_destination) {
        return Err(AppError::Message(
            "归档展开包含非法的路径符号链接".to_string(),
        ));
    }

    for child in fs::read_dir(&nested)?.flatten() {
        let file_name = child.file_name();
        // Reject path-component names that escape the destination.
        let name_str = file_name.to_string_lossy();
        if name_str == ".." || name_str == "." || name_str.contains('/') || name_str.contains('\\')
        {
            return Err(AppError::Message(format!(
                "归档包含非法路径条目：{}",
                name_str
            )));
        }
        let target = destination.join(&file_name);
        if target.exists() {
            // Avoid clobbering an entry that already exists at the destination.
            if target.is_dir() {
                fs::remove_dir_all(&target)?;
            } else {
                fs::remove_file(&target)?;
            }
        }
        fs::rename(child.path(), target)?;
    }
    fs::remove_dir_all(nested)?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn query_disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }
    let clean = display_path(path);
    let wide: Vec<u16> = std::ffi::OsStr::new(&clean)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok != 0 && total > 0 {
        Some((avail, total))
    } else {
        None
    }
}

#[cfg(not(target_os = "windows"))]
fn query_disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

fn format_bytes_gb(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 1.0 {
        format!("{:.1} GB", gb)
    } else {
        let mb = bytes as f64 / (1024.0 * 1024.0);
        format!("{:.0} MB", mb)
    }
}

fn probe_disk_space(app: &AppState) -> Option<HealthCheck> {
    let (avail, total) = query_disk_space(&app.root)?;
    const MB: u64 = 1024 * 1024;
    const GB: u64 = 1024 * MB;
    let status = if avail < 500 * MB {
        CheckStatus::Error
    } else if avail < 2 * GB {
        CheckStatus::Warning
    } else {
        CheckStatus::Ok
    };
    Some(HealthCheck {
        id: "disk-space".to_string(),
        label: "便携盘可用空间".to_string(),
        status,
        message: format!(
            "可用 {} / 共 {}",
            format_bytes_gb(avail),
            format_bytes_gb(total)
        ),
    })
}

fn portable_npm_health_check(app: &AppState, node_view: Option<&ToolView>) -> Option<HealthCheck> {
    let node_root = app.path("apps/node");
    if !node_root.exists() {
        return None;
    }
    let npm = match node_view {
        Some(view) if view.status == ToolStatus::Ready => Ok("就绪".to_string()),
        Some(view) => Err(view
            .last_error
            .clone()
            .unwrap_or_else(|| "Node/npm 未就绪".into())),
        None => validate_portable_npm(app),
    };
    Some(match npm {
        Ok(version) => HealthCheck {
            id: "portable-npm".to_string(),
            label: "便携 Node/npm".to_string(),
            status: CheckStatus::Ok,
            message: format!("npm {}", version),
        },
        Err(error) => HealthCheck {
            id: "portable-npm".to_string(),
            label: "便携 Node/npm".to_string(),
            status: CheckStatus::Error,
            message: error,
        },
    })
}

fn stale_backup_health_check(app: &AppState) -> Option<HealthCheck> {
    let extract_dir = app.path("cache/extract");
    let entries = fs::read_dir(extract_dir).ok()?;
    let mut backups = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with("-backup") {
            backups.push(name);
        }
    }
    if backups.is_empty() {
        return None;
    }
    backups.sort();
    Some(HealthCheck {
        id: "stale-backups".to_string(),
        label: "残留更新备份".to_string(),
        status: CheckStatus::Warning,
        message: format!(
            "发现未清理的更新备份（{}），对应工具上次更新可能中断",
            backups.join(", ")
        ),
    })
}

fn local_run_cache_health_check(app: &AppState, tools: &[ToolView]) -> Option<HealthCheck> {
    let registry = load_local_run_registry(app);
    if registry.tools.is_empty() {
        return None;
    }
    let names: Vec<String> = registry
        .tools
        .keys()
        .map(|id| {
            tools
                .iter()
                .find(|t| &t.id == id)
                .map(|t| t.name.clone())
                .unwrap_or_else(|| id.clone())
        })
        .collect();
    Some(HealthCheck {
        id: "local-run-cache".to_string(),
        label: "本机 SSD 运行缓存".to_string(),
        status: CheckStatus::Ok,
        message: format!("已启用：{}", names.join("、")),
    })
}

/// Probe the portable root's small-file write speed by writing and deleting
/// 10 tiny files in `state/temp/`. Returns (ms_per_file, CheckStatus, message).
///
/// Skipped entirely when `force` is false so normal dashboard loads stay fast.
fn probe_write_speed(app: &AppState, force: bool) -> Option<HealthCheck> {
    if !force {
        return None;
    }

    let probe_dir = app.path("state/temp").join(format!(
        "_speed_probe_{}",
        OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    if fs::create_dir_all(&probe_dir).is_err() {
        return Some(HealthCheck {
            id: "root-write-speed".to_string(),
            label: "根目录写入速度".to_string(),
            status: CheckStatus::Error,
            message: "无法创建临时目录进行写入速度检测".to_string(),
        });
    }

    const NUM_FILES: usize = 10;
    let start = std::time::Instant::now();
    let mut ok = true;
    for i in 0..NUM_FILES {
        let path = probe_dir.join(format!("probe_{}.tmp", i));
        if fs::write(&path, [0u8; 100]).is_err() {
            ok = false;
            break;
        }
    }
    // Sync the directory to flush metadata to disk (approximate on Windows).
    let _ = std::fs::File::open(&probe_dir).and_then(|f| f.sync_data());

    let elapsed_ms = start.elapsed().as_millis() as u64;
    let _ = fs::remove_dir_all(&probe_dir);

    if !ok || NUM_FILES == 0 {
        return Some(HealthCheck {
            id: "root-write-speed".to_string(),
            label: "根目录写入速度".to_string(),
            status: CheckStatus::Error,
            message: "写入速度检测失败".to_string(),
        });
    }

    let ms_per_file = (elapsed_ms as f64 / NUM_FILES as f64).max(0.001);

    let (status, message) = if ms_per_file <= 5.0 {
        (
            CheckStatus::Ok,
            format!("写入速度正常（约 {:.0} 个文件/秒）", 1000.0 / ms_per_file),
        )
    } else if ms_per_file <= 100.0 {
        (
            CheckStatus::Warning,
            format!(
                "写入速度偏慢（约 {:.0} 个文件/秒），大型 AI CLI 安装可能需要较长时间",
                1000.0 / ms_per_file
            ),
        )
    } else {
        (
            CheckStatus::Error,
            format!(
                "写入速度极慢（约 {:.0} 个文件/秒），npm 安装/更新可能超时失败。建议：在设置中增大超时时间",
                1000.0 / ms_per_file
            ),
        )
    };

    Some(HealthCheck {
        id: "root-write-speed".to_string(),
        label: "根目录写入速度".to_string(),
        status,
        message,
    })
}

fn summarize_checks(checks: &[HealthCheck]) -> HealthSummary {
    if checks
        .iter()
        .any(|check| check.status == CheckStatus::Error)
    {
        HealthSummary::Unhealthy
    } else if checks
        .iter()
        .any(|check| check.status == CheckStatus::Warning)
    {
        HealthSummary::Warning
    } else {
        HealthSummary::Healthy
    }
}

fn render_diagnostics_report(dashboard: &Dashboard, marketplace: &MarketplaceFile) -> String {
    let mut report = String::new();
    report.push_str("# Portable AI Dev Kit Diagnostics\n\n");
    report.push_str("## Environment\n\n");
    report.push_str(&format!("- Root: `{}`\n", dashboard.root));
    report.push_str(&format!("- Workspace: `{}`\n", dashboard.workspace));
    report.push_str(&format!(
        "- Workspace Path: `{}`\n",
        dashboard.workspace_path
    ));
    report.push_str(&format!("- Network Mode: `{}`\n", dashboard.network_mode));
    report.push_str(&format!(
        "- Auto Open Workspace: `{}`\n\n",
        dashboard.auto_open_workspace
    ));

    report.push_str("## Health\n\n");
    report.push_str(&format!("- Summary: `{:?}`\n\n", dashboard.health.summary));
    for check in &dashboard.health.checks {
        report.push_str(&format!(
            "- `{}` / {}: `{:?}` - {}\n",
            check.id, check.label, check.status, check.message
        ));
    }

    report.push_str("\n## Tools\n\n");
    for tool in &dashboard.tools {
        report.push_str(&format!(
            "- `{}` / {}: `{:?}`; installed=`{}`; wanted=`{}`; host=`{}`; base=`{}`; launch=`{}`\n",
            tool.id,
            tool.name,
            tool.status,
            tool.installed_version.as_deref().unwrap_or("not detected"),
            tool.wanted_version.as_deref().unwrap_or("not set"),
            tool.host_version.as_deref().unwrap_or("not detected"),
            tool.base_path,
            tool.launch_path.as_deref().unwrap_or("not found"),
        ));
        if let Some(error) = &tool.last_error {
            report.push_str(&format!("  - Last Error: {}\n", error));
        }
    }

    report.push_str("\n## Marketplace\n\n");
    report.push_str(&format!(
        "- Configured Tools: `{}`\n",
        marketplace.tools.len()
    ));
    for tool in &marketplace.tools {
        report.push_str(&format!(
            "- `{}` / {}: package=`{}`, category=`{}`, homepage=`{}`\n",
            tool.id, tool.name, tool.package_name, tool.category, tool.homepage
        ));
    }

    report
}

fn status_label(status: &ToolStatus) -> &'static str {
    match status {
        ToolStatus::Ready => "可用",
        ToolStatus::Missing => "未安装",
        ToolStatus::Partial => "不完整",
    }
}

pub fn add_custom_tool(
    app: &AppState,
    name: String,
    install_type: &str,
    package_name: Option<String>,
    script_url: Option<String>,
    bin_name: Option<String>,
) -> Result<String, AppError> {
    let _action_guard = ACTION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    add_custom_tool_unlocked(app, name, install_type, package_name, script_url, bin_name)
}

fn add_custom_tool_unlocked(
    app: &AppState,
    name: String,
    install_type: &str,
    package_name: Option<String>,
    script_url: Option<String>,
    bin_name: Option<String>,
) -> Result<String, AppError> {
    // Sanitize name to generate a valid tool ID (ASCII-only to avoid
    // codepage issues in Windows .bat / cmd execution).
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err(AppError::Message("工具名称不能为空".to_string()));
    }
    if trimmed_name.chars().count() > 64 {
        return Err(AppError::Message(
            "工具名称过长（最多 64 字符）".to_string(),
        ));
    }
    let mut id_name: String = trimmed_name
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    // Collapse leading/trailing dashes.
    id_name = id_name.trim_matches(|c| c == '-' || c == '_').to_string();
    if id_name.is_empty() {
        // Fallback: derive ASCII id from package name / script url / hash.
        let fallback_src = package_name
            .as_deref()
            .or(script_url.as_deref())
            .unwrap_or("");
        id_name = fallback_src
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        id_name = id_name.trim_matches(|c| c == '-' || c == '_').to_string();
        if id_name.is_empty() {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hash::hash(&trimmed_name, &mut hasher);
            id_name = format!(
                "tool-{:x}",
                std::hash::Hasher::finish(&hasher) & 0xffff_ffff
            );
        }
    }
    let tool_id = format!("custom-{}", id_name);
    let new_tool_id = tool_id.clone();

    // Load existing manifest to check for duplicate IDs
    let manifest = load_manifest(app)?;
    if manifest.tools.iter().any(|t| t.id == tool_id) {
        return Err(AppError::Message(format!("工具 '{}' 已存在", trimmed_name)));
    }

    // Load custom tools file
    let custom_path = app.path(CUSTOM_TOOLS_PATH);
    let mut custom_file = if custom_path.exists() {
        let raw = fs::read_to_string(&custom_path)?;
        match serde_json::from_str::<CustomToolsFile>(&raw) {
            Ok(parsed) => parsed,
            Err(error) => {
                return Err(AppError::Message(format!(
                    "无法解析 custom-tools.json：{}",
                    error
                )))
            }
        }
    } else {
        CustomToolsFile::default()
    };

    if custom_file.tools.iter().any(|t| t.id == tool_id) {
        return Err(AppError::Message(format!("工具 '{}' 已存在", trimmed_name)));
    }

    let base_path = format!("tools/custom/custom-{}", id_name);

    let name = trimmed_name.to_string();

    let tool = if install_type == "powershell-script" {
        let script_url_val =
            script_url.ok_or_else(|| AppError::Message("脚本 URL 不能为空".to_string()))?;
        let script_url_val = script_url_val.trim().to_string();
        if script_url_val.is_empty() {
            return Err(AppError::Message("脚本 URL 不能为空".to_string()));
        }
        validate_script_url(&script_url_val)?;

        let actual_bin = bin_name.unwrap_or_default().trim().to_string();
        // Reject any path-like component to prevent the binary entry from
        // escaping the tool base directory via resolve_tool_relative. The
        // executable must be a single filename — no separators, no parent
        // refs, no drive letters.
        if actual_bin.contains('/')
            || actual_bin.contains('\\')
            || actual_bin.contains("..")
            || actual_bin.contains(':')
        {
            return Err(AppError::Message(
                "可执行文件名不能包含路径分隔符或上级目录引用".to_string(),
            ));
        }
        let actual_bin = if actual_bin.is_empty() {
            format!("{}.exe", id_name)
        } else if !actual_bin.to_lowercase().ends_with(".exe")
            && !actual_bin.to_lowercase().ends_with(".cmd")
            && !actual_bin.to_lowercase().ends_with(".bat")
        {
            format!("{}.exe", actual_bin)
        } else {
            actual_bin
        };

        let host_bin = actual_bin
            .strip_suffix(".exe")
            .or_else(|| actual_bin.strip_suffix(".cmd"))
            .or_else(|| actual_bin.strip_suffix(".bat"))
            .unwrap_or(&actual_bin)
            .to_string();

        ToolDefinition {
            id: tool_id,
            name,
            kind: ToolKind::AiCli,
            required: false,
            base_path,
            package_name: None,
            version_command: vec![actual_bin.clone(), "--version".to_string()],
            host_version_command: vec![host_bin, "--version".to_string()],
            bin_paths: vec![actual_bin.clone()],
            run_command: vec![actual_bin.clone()],
            login_command: vec![actual_bin],
            install: InstallDefinition {
                install_type: InstallType::PowershellScript,
                depends_on: vec![],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: Some(script_url_val),
                script_args: vec![],
                sha256: None,
            },
        }
    } else {
        let package_name_val =
            package_name.ok_or_else(|| AppError::Message("NPM 包名不能为空".to_string()))?;
        let mut package_name_val = package_name_val.trim().to_string();
        if package_name_val.is_empty() {
            return Err(AppError::Message("NPM 包名不能为空".to_string()));
        }
        let bin_name = if is_qoder_package_alias(&package_name_val) {
            package_name_val = "@qoder-ai/qodercli".to_string();
            "qodercli".to_string()
        } else {
            id_name.clone()
        };

        let bin_path = format!("node_modules/.bin/{}.cmd", bin_name);

        ToolDefinition {
            id: tool_id,
            name,
            kind: ToolKind::AiCli,
            required: false,
            base_path,
            package_name: Some(package_name_val),
            version_command: vec![bin_path.clone(), "--version".to_string()],
            host_version_command: vec![bin_name, "--version".to_string()],
            bin_paths: vec![bin_path.clone()],
            run_command: vec![bin_path.clone()],
            login_command: vec![bin_path],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        }
    };

    custom_file.tools.push(tool);

    // Save custom tools atomically. fs::rename on Windows uses
    // MOVEFILE_REPLACE_EXISTING, so this single syscall replaces any
    // existing file without a TOCTOU window.
    let config_dir = app.path("config");
    fs::create_dir_all(&config_dir)?;
    let temp_path = config_dir.join("custom-tools.json.tmp");
    fs::write(&temp_path, serde_json::to_string_pretty(&custom_file)?)?;
    fs::rename(&temp_path, &custom_path)?;

    Ok(new_tool_id)
}

pub fn delete_custom_tool(app: &AppState, tool_id: String) -> Result<(), AppError> {
    let _action_guard = ACTION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !tool_id.starts_with("custom-") {
        return Err(AppError::Message("只能删除自定义工具".to_string()));
    }

    // First uninstall it if it's installed (removes files). We do NOT abort
    // deletion if uninstall fails (the user explicitly chose to delete), but
    // surface the error to stderr so it ends up in the .log for debugging.
    let manifest = load_manifest(app)?;
    if let Some(tool) = manifest.tools.iter().find(|t| t.id == tool_id) {
        if let Err(error) = uninstall_tool(app, tool) {
            eprintln!(
                "warning: 删除自定义工具 {} 时清理文件失败: {}",
                tool_id, error
            );
        }
    }

    // Load custom tools file
    let custom_path = app.path(CUSTOM_TOOLS_PATH);
    if custom_path.exists() {
        let raw = fs::read_to_string(&custom_path)?;
        let mut custom_file = serde_json::from_str::<CustomToolsFile>(&raw).unwrap_or_default();
        let original_len = custom_file.tools.len();
        custom_file.tools.retain(|t| t.id != tool_id);
        if custom_file.tools.len() < original_len {
            fs::write(&custom_path, serde_json::to_string_pretty(&custom_file)?)?;
        }
    }

    Ok(())
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod process_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "windows")]
    use std::os::windows::process::ExitStatusExt;

    fn fixture() -> (tempfile::TempDir, AppState) {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("config")).unwrap();
        fs::write(
            temp.path().join(MANIFEST_PATH),
            r#"{
              "schemaVersion": 1,
              "networkModes": {"global": {"npmRegistry": "https://registry.npmjs.org/", "archiveSource": "global"}},
              "tools": [{
                "id": "node",
                "name": "Node.js",
                "kind": "runtime",
                "required": true,
                "basePath": "apps/node",
                "versionCommand": ["node.exe", "--version"],
                "binPaths": ["node.exe"],
                "install": {"type": "archive", "archiveName": "node.zip", "installerType": "zip", "urls": {"global": "https://example.invalid/node.zip"}}
              }]
            }"#,
        )
        .unwrap();
        fs::write(
            temp.path().join(SETTINGS_PATH),
            r#"{"networkMode":"global","workspacePath":"workspace","autoOpenWorkspace":false}"#,
        )
        .unwrap();
        seed_package_files(temp.path());
        let app = AppState {
            root: temp.path().to_path_buf(),
        };
        (temp, app)
    }

    fn seed_package_files(root: &Path) {
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("Start.cmd"), "@echo off").unwrap();
        fs::write(root.join("README.md"), "readme").unwrap();
        fs::write(root.join("README.zh-CN.md"), "readme").unwrap();
        fs::write(root.join("docs").join("screenshot.png"), "").unwrap();
        fs::write(root.join("Portable-AI-Dev-Kit.exe"), "").unwrap();
    }

    #[test]
    fn bootstrap_creates_portable_directories_and_state() {
        let (_temp, app) = fixture();
        bootstrap_kit(&app).unwrap();
        assert!(app.path("apps").exists());
        assert!(app.path("state/home").exists());
        assert!(app.path("workspace").exists());
        assert!(app.path(STATE_PATH).exists());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn archive_failed_final_probe_restores_previous_install() {
        let (_temp, app) = fixture();
        let manifest = load_manifest(&app).unwrap();
        let settings = load_settings(&app).unwrap();
        let mut tool = manifest.tools[0].clone();
        let archive_name = format!(
            "transaction-test-{}.tar",
            app.root.file_name().unwrap().to_string_lossy()
        );
        tool.install.archive_name = Some(archive_name.clone());
        let destination = app.path(&tool.base_path);
        fs::create_dir_all(&destination).unwrap();
        fs::write(destination.join("node.exe"), "previous installation").unwrap();

        let source = app.path("archive-source");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("node.exe"), "invalid replacement executable").unwrap();
        let archive = app.path(&format!("cache/downloads/{}", archive_name));
        fs::create_dir_all(archive.parent().unwrap()).unwrap();
        let output = Command::new("tar.exe")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(&source)
            .arg(".")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", command_output(&output));

        let result = install_tool(
            &app,
            &manifest,
            &settings,
            &tool,
            std::time::Duration::from_secs(5),
            false,
        );
        let _ = fs::remove_file(
            env::temp_dir()
                .join("portable-ai-dev-kit/archives")
                .join(&archive_name),
        );
        let result = result.unwrap();

        assert!(!result.success);
        assert_eq!(
            fs::read_to_string(destination.join("node.exe")).unwrap(),
            "previous installation"
        );
        assert!(!app.path("cache/extract/node-backup").exists());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn locked_destination_rollback_reports_failure_and_preserves_backup() {
        use std::os::windows::fs::OpenOptionsExt;

        let (_temp, app) = fixture();
        let manifest = load_manifest(&app).unwrap();
        let tool = &manifest.tools[0];
        let destination = app.path(&tool.base_path);
        let backup = app.path("cache/extract/node-backup");
        fs::create_dir_all(&destination).unwrap();
        fs::create_dir_all(&backup).unwrap();
        fs::write(destination.join("node.exe"), "invalid replacement").unwrap();
        fs::write(backup.join("node.exe"), "previous installation").unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(destination.join("node.exe"))
            .unwrap();

        let result = rollback_staged_install(&app, tool);
        drop(locked);

        assert!(result.is_err(), "a blocked rollback must report failure");
        assert_eq!(
            fs::read_to_string(backup.join("node.exe")).unwrap(),
            "previous installation"
        );
    }

    #[test]
    fn swap_preserves_unresolved_previous_backup() {
        let (_temp, app) = fixture();
        let manifest = load_manifest(&app).unwrap();
        let tool = &manifest.tools[0];
        let destination = app.path(&tool.base_path);
        let backup = app.path("cache/extract/node-backup");
        let staging = app.path("cache/extract/node-staging");
        for path in [&destination, &backup, &staging] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(destination.join("node.exe"), "failed installation").unwrap();
        fs::write(backup.join("node.exe"), "previous installation").unwrap();
        fs::write(staging.join("node.exe"), "next attempt").unwrap();

        assert!(swap_staged_install_into_place(&app, tool, &staging).is_err());
        assert_eq!(
            fs::read_to_string(backup.join("node.exe")).unwrap(),
            "previous installation"
        );
        assert_eq!(
            fs::read_to_string(destination.join("node.exe")).unwrap(),
            "failed installation"
        );
        assert!(staging.exists());
    }

    #[test]
    fn dashboard_reports_missing_required_tool() {
        let (_temp, app) = fixture();
        let dashboard = get_dashboard(&app, false).unwrap();
        assert_eq!(dashboard.tools.len(), 1);
        assert_eq!(dashboard.tools[0].status, ToolStatus::Missing);
        assert_eq!(dashboard.health.summary, HealthSummary::Warning);
    }

    #[test]
    fn dashboard_clears_stale_version_when_tool_directory_is_missing() {
        let (_temp, app) = fixture();
        let mut state = ToolStateFile::default();
        state.tools.insert(
            "node".to_string(),
            PersistedToolState {
                installed_version: Some("v0.0.1".to_string()),
                installed_at: Some("2026-01-01T00:00:00Z".to_string()),
                last_error: Some("old error".to_string()),
                ..PersistedToolState::default()
            },
        );
        save_state(&app, &state).unwrap();

        let dashboard = get_dashboard(&app, false).unwrap();
        assert_eq!(dashboard.tools[0].status, ToolStatus::Missing);
        assert_eq!(dashboard.tools[0].installed_version, None);
        assert!(dashboard.tools[0]
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("未找到安装目录"));

        let saved = load_state(&app).unwrap();
        assert_eq!(
            saved
                .tools
                .get("node")
                .and_then(|tool| tool.installed_version.as_deref()),
            None
        );
    }

    #[test]
    fn dashboard_replaces_stale_error_when_tool_entrypoint_is_missing() {
        let (_temp, app) = fixture();
        fs::create_dir_all(app.path("apps/node")).unwrap();
        let mut state = ToolStateFile::default();
        state.tools.insert(
            "node".to_string(),
            PersistedToolState {
                installed_version: Some("v0.0.1".to_string()),
                last_error: Some("old npm error".to_string()),
                ..PersistedToolState::default()
            },
        );
        save_state(&app, &state).unwrap();

        let dashboard = get_dashboard(&app, false).unwrap();
        assert_eq!(dashboard.tools[0].status, ToolStatus::Partial);
        assert_eq!(dashboard.tools[0].installed_version, None);
        assert!(dashboard.tools[0]
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("node.exe"));
        assert!(!dashboard.tools[0]
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("old npm error"));
    }

    #[test]
    fn ready_tool_rechecks_version_and_clears_stale_error() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "codex".to_string(),
            name: "Codex CLI".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/codex".to_string(),
            package_name: Some("@openai/codex@latest".to_string()),
            version_command: vec![
                "node_modules/.bin/codex.cmd".to_string(),
                "--version".to_string(),
            ],
            host_version_command: vec![],
            bin_paths: vec!["node_modules/.bin/codex.cmd".to_string()],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        let bin_path = app
            .path(&tool.base_path)
            .join("node_modules/.bin/codex.cmd");
        fs::create_dir_all(bin_path.parent().unwrap()).unwrap();
        fs::write(&bin_path, "@echo off\r\necho codex-cli 1.2.3\r\n").unwrap();
        let mut state = ToolStateFile::default();
        state.tools.insert(
            tool.id.clone(),
            PersistedToolState {
                installed_version: Some("codex-cli 0.0.1".to_string()),
                last_error: Some("old npm error".to_string()),
                ..PersistedToolState::default()
            },
        );

        let view = tool_view(&app, &tool, &mut state, false).unwrap();
        assert_eq!(view.status, ToolStatus::Ready);
        assert_eq!(view.installed_version.as_deref(), Some("codex-cli 1.2.3"));
        assert_eq!(view.last_error, None);
        assert_eq!(
            state
                .tools
                .get(&tool.id)
                .and_then(|tool| tool.last_error.as_deref()),
            None
        );
    }

    #[test]
    fn ready_tool_uses_cached_version_until_forced_refresh() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "claude".to_string(),
            name: "Claude Code".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/claude".to_string(),
            package_name: Some("@anthropic-ai/claude-code@latest".to_string()),
            version_command: vec![
                "node_modules/.bin/claude.cmd".to_string(),
                "--version".to_string(),
            ],
            host_version_command: vec![],
            bin_paths: vec!["node_modules/.bin/claude.cmd".to_string()],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        let bin_path = app
            .path(&tool.base_path)
            .join("node_modules/.bin/claude.cmd");
        fs::create_dir_all(bin_path.parent().unwrap()).unwrap();
        fs::write(&bin_path, "@echo off\r\necho 2.1.168 (Claude Code)\r\n").unwrap();
        let mut state = ToolStateFile::default();
        state.tools.insert(
            tool.id.clone(),
            PersistedToolState {
                installed_version: Some("2.1.133 (Claude Code)".to_string()),
                ..PersistedToolState::default()
            },
        );

        let view = tool_view(&app, &tool, &mut state, false).unwrap();
        assert_eq!(
            view.installed_version.as_deref(),
            Some("2.1.133 (Claude Code)")
        );
        assert_eq!(
            state
                .tools
                .get(&tool.id)
                .and_then(|tool| tool.installed_version.as_deref()),
            Some("2.1.133 (Claude Code)")
        );

        let view = tool_view(&app, &tool, &mut state, true).unwrap();
        assert_eq!(
            view.installed_version.as_deref(),
            Some("2.1.168 (Claude Code)")
        );
        assert_eq!(
            state
                .tools
                .get(&tool.id)
                .and_then(|tool| tool.installed_version.as_deref()),
            Some("2.1.168 (Claude Code)")
        );
    }

    #[test]
    fn dashboard_rejects_non_runnable_node_binary() {
        let (_temp, app) = fixture();
        fs::create_dir_all(app.path("apps/node")).unwrap();
        fs::copy(env::current_exe().unwrap(), app.path("apps/node/node.exe")).unwrap();
        fs::write(
            app.path("apps/node/npm.cmd"),
            "@echo off\r\necho 10.0.0\r\n",
        )
        .unwrap();
        let dashboard = get_dashboard(&app, false).unwrap();
        assert_eq!(dashboard.tools[0].status, ToolStatus::Partial);
    }

    #[test]
    fn dashboard_reports_partial_node_when_npm_is_broken() {
        let (_temp, app) = fixture();
        fs::create_dir_all(app.path("apps/node")).unwrap();
        fs::write(app.path("apps/node/node.exe"), "").unwrap();

        let dashboard = get_dashboard(&app, false).unwrap();
        assert_eq!(dashboard.tools[0].status, ToolStatus::Partial);
        assert!(dashboard.tools[0]
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("Node/npm"));

        let npm_check = dashboard
            .health
            .checks
            .iter()
            .find(|check| check.id == "portable-npm")
            .expect("portable npm check missing");
        assert_eq!(npm_check.status, CheckStatus::Error);
    }

    #[test]
    fn freebuff_patch_adds_update_restart_when_stream_patch_exists() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "custom-freebuff".to_string(),
            name: "freebuff".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/custom/custom-freebuff".to_string(),
            package_name: Some("freebuff".to_string()),
            version_command: vec![],
            host_version_command: vec![],
            bin_paths: vec![],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        let index_path = app
            .path(&tool.base_path)
            .join("node_modules/freebuff/index.js");
        fs::create_dir_all(index_path.parent().unwrap()).unwrap();
        fs::write(
            &index_path,
            r#"const { spawn } = require('child_process')
// Portable AI Dev Kit stream patch
async function checkForUpdates(runningProcess, exitListener) {
  try {
      await new Promise((resolve) => {
        runningProcess.kill('SIGTERM')
        setTimeout(() => {
          if (!exited) {
            runningProcess.kill('SIGKILL')
            setTimeout(() => resolve(), 1000)
          }
        }, 5000)
      })
  } catch (error) {
    // Ignore update failures
  }
}
"#,
        )
        .unwrap();

        let note = patch_freebuff_index(&app, &tool).unwrap().unwrap();
        let patched = fs::read_to_string(index_path).unwrap();
        assert!(note.contains("update restart patched"));
        assert!(patched.contains("Portable AI Dev Kit stream patch"));
        assert!(patched.contains("Portable AI Dev Kit update restart patch"));
        assert!(patched.contains("portableUpdateKilledProcess = true"));
    }

    #[test]
    fn freebuff_version_is_refreshed_even_when_state_has_old_version() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "custom-freebuff".to_string(),
            name: "freebuff".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/custom/custom-freebuff".to_string(),
            package_name: Some("freebuff".to_string()),
            version_command: vec![
                "node_modules/.bin/freebuff.cmd".to_string(),
                "--version".to_string(),
            ],
            host_version_command: vec![],
            bin_paths: vec!["node_modules/.bin/freebuff.cmd".to_string()],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        let bin_path = app
            .path(&tool.base_path)
            .join("node_modules/.bin/freebuff.cmd");
        fs::create_dir_all(bin_path.parent().unwrap()).unwrap();
        fs::write(&bin_path, "@echo off\r\necho 0.0.100\r\n").unwrap();
        let mut state = ToolStateFile::default();
        state.tools.insert(
            tool.id.clone(),
            PersistedToolState {
                installed_version: Some("0.0.95".to_string()),
                ..PersistedToolState::default()
            },
        );

        let view = tool_view(&app, &tool, &mut state, true).unwrap();
        assert_eq!(view.installed_version.as_deref(), Some("0.0.100"));
        assert_eq!(
            state
                .tools
                .get(&tool.id)
                .and_then(|tool| tool.installed_version.as_deref()),
            Some("0.0.100")
        );
    }

    #[test]
    fn failed_required_version_probe_marks_tool_partial() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "custom-opencode".to_string(),
            name: "OpenCode".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/custom/custom-opencode".to_string(),
            package_name: Some("opencode-ai@latest".to_string()),
            version_command: vec![
                "node_modules/.bin/opencode.cmd".to_string(),
                "--version".to_string(),
            ],
            host_version_command: vec![],
            bin_paths: vec!["node_modules/.bin/opencode.cmd".to_string()],
            run_command: vec!["node_modules/.bin/opencode.cmd".to_string()],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        let entry = app.path(&tool.base_path).join(&tool.bin_paths[0]);
        fs::create_dir_all(entry.parent().unwrap()).unwrap();
        fs::write(&entry, "@echo off\r\nexit /b 1\r\n").unwrap();

        let mut state = ToolStateFile::default();
        let view = tool_view(&app, &tool, &mut state, true).unwrap();

        assert_eq!(view.status, ToolStatus::Partial);
        assert!(view
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("版本验证失败"));
    }

    #[test]
    fn display_path_removes_windows_extended_prefix() {
        let path = PathBuf::from(r"\\?\E:\kit\config");
        assert_eq!(display_path(&path), r"E:\kit\config");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn tar_timestamp_restore_warnings_are_tolerated() {
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(1),
            stdout: vec![],
            stderr: b"node-v24.11.1-win-x64/node_modules/npm/package.json: Can't restore time: Invalid argument\r\nnode-v24.11.1-win-x64/node_modules/npm/README.md: Can't restore time: Invalid argument\r\nnode-v24.11.1-win-x64/npm: Can't restore time: Invalid argument\r\ntar.exe: Error exit delayed from previous errors.\r\n".to_vec(),
        };

        assert!(tar_output_only_has_timestamp_warnings(&output));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn tar_real_errors_are_not_tolerated() {
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(1),
            stdout: vec![],
            stderr: b"node.zip: Truncated ZIP file\r\n".to_vec(),
        };

        assert!(!tar_output_only_has_timestamp_warnings(&output));
    }

    #[test]
    fn manifest_rejects_tool_paths_that_escape_root() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MANIFEST_PATH),
            r#"{
              "schemaVersion": 1,
              "networkModes": {"global": {"npmRegistry": "https://registry.npmjs.org/", "archiveSource": "global"}},
              "tools": [{
                "id": "bad",
                "name": "Bad",
                "kind": "runtime",
                "required": true,
                "basePath": "../outside",
                "binPaths": ["bad.exe"],
                "install": {"type": "archive", "archiveName": "bad.zip", "installerType": "zip", "urls": {"global": "https://example.invalid/bad.zip"}}
              }]
            }"#,
        )
        .unwrap();

        let error = load_manifest(&app).unwrap_err();
        assert!(error.to_string().contains("basePath"));
    }

    #[test]
    fn marketplace_rejects_non_http_homepage() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MARKETPLACE_PATH),
            r#"{"tools":[{"id":"bad","name":"Bad","description":"bad","packageName":"bad","category":"AI CLI","homepage":"javascript:alert(1)"}]}"#,
        )
        .unwrap();

        let error = get_marketplace_tools(&app).unwrap_err();
        assert!(error.to_string().contains("homepage"));
    }

    #[test]
    fn manifest_rejects_invalid_sha256() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MANIFEST_PATH),
            r#"{
              "schemaVersion": 1,
              "networkModes": {"global": {"npmRegistry": "https://registry.npmjs.org/", "archiveSource": "global"}},
              "tools": [{
                "id": "bad",
                "name": "Bad",
                "kind": "runtime",
                "required": true,
                "basePath": "apps/bad",
                "binPaths": ["bad.exe"],
                "install": {"type": "archive", "archiveName": "bad.zip", "installerType": "zip", "sha256": "bad", "urls": {"global": "https://example.invalid/bad.zip"}}
              }]
            }"#,
        )
        .unwrap();

        let error = load_manifest(&app).unwrap_err();
        assert!(error.to_string().contains("sha256"));
    }

    #[test]
    fn manifest_rejects_invalid_script_arg() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MANIFEST_PATH),
            r#"{
              "schemaVersion": 1,
              "networkModes": {"global": {"npmRegistry": "https://registry.npmjs.org/", "archiveSource": "global"}},
              "tools": [{
                "id": "bad",
                "name": "Bad",
                "kind": "ai-cli",
                "required": false,
                "basePath": "tools/bad",
                "binPaths": ["bad.exe"],
                "install": {"type": "powershell-script", "scriptUrl": "https://example.invalid/install.ps1", "scriptArgs": ["--skip-path\nbad"]}
              }]
            }"#,
        )
        .unwrap();

        let error = load_manifest(&app).unwrap_err();
        assert!(error.to_string().contains("scriptArg"));
    }

    #[test]
    fn manifest_loads_script_args() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MANIFEST_PATH),
            r#"{
              "schemaVersion": 1,
              "networkModes": {"global": {"npmRegistry": "https://registry.npmjs.org/", "archiveSource": "global"}},
              "tools": [{
                "id": "agy",
                "name": "AGY",
                "kind": "ai-cli",
                "required": false,
                "basePath": "tools/agy",
                "binPaths": ["agy.exe"],
                "install": {
                  "type": "powershell-script",
                  "scriptUrl": "https://example.invalid/install.ps1",
                  "scriptArgs": ["--skip-path", "--skip-aliases"],
                  "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
                }
              }]
            }"#,
        )
        .unwrap();

        let manifest = load_manifest(&app).unwrap();
        assert_eq!(
            manifest.tools[0].install.script_args,
            vec!["--skip-path".to_string(), "--skip-aliases".to_string()]
        );
    }

    #[test]
    fn health_omits_static_download_integrity_checks() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MANIFEST_PATH),
            r#"{
              "schemaVersion": 1,
              "networkModes": {"global": {"npmRegistry": "https://registry.npmjs.org/", "archiveSource": "global"}},
              "tools": [{
                "id": "node",
                "name": "Node.js",
                "kind": "runtime",
                "required": true,
                "basePath": "apps/node",
                "binPaths": ["node.exe"],
                "install": {"type": "archive", "archiveName": "node.zip", "installerType": "zip", "urls": {"global": "https://example.invalid/node.zip"}}
              }]
            }"#,
        )
        .unwrap();
        let dashboard = get_dashboard(&app, false).unwrap();
        assert!(
            !dashboard
                .health
                .checks
                .iter()
                .any(|check| check.id.starts_with("download-integrity-")),
            "static download integrity checks should not clutter UI health panel"
        );
    }

    #[test]
    fn verify_download_integrity_rejects_hash_mismatch() {
        let (_temp, app) = fixture();
        let path = app.path("cache/downloads/test.txt");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "hello").unwrap();
        let tool = ToolDefinition {
            id: "hash-test".to_string(),
            name: "Hash Test".to_string(),
            kind: ToolKind::Runtime,
            required: false,
            base_path: "apps/hash-test".to_string(),
            package_name: None,
            version_command: vec![],
            host_version_command: vec![],
            bin_paths: vec![],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Archive,
                depends_on: vec![],
                archive_name: Some("test.txt".to_string()),
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: Some(
                    "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
                ),
            },
        };

        let error = verify_download_integrity(&tool, &path).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("expected="));
    }

    #[test]
    fn quote_cmd_arg_escapes_batch_expansion_tokens() {
        let quoted = quote_cmd_arg("%PATH% & echo !SECRET!");
        assert!(quoted.contains("%%PATH%%"));
        assert!(quoted.contains("^!SECRET^!"));
        assert!(quoted.starts_with('"'));
        assert!(quoted.ends_with('"'));
    }

    #[test]
    fn save_settings_sanitizes_workspace_path_and_creates_directory() {
        let (_temp, app) = fixture();
        save_settings(&app, "global", r"..\evil\workspace", true, 600).unwrap();

        let saved: Settings =
            serde_json::from_str(&fs::read_to_string(app.path(SETTINGS_PATH)).unwrap()).unwrap();
        assert_eq!(saved.network_mode, "global");
        assert_eq!(saved.workspace_path, "workspace");
        assert!(app.path("workspace").exists());
    }

    #[test]
    fn save_settings_accepts_absolute_workspace_inside_root() {
        let (_temp, app) = fixture();
        let workspace = app.path("workspace").join("nested");
        save_settings(&app, "global", &display_path(&workspace), false, 600).unwrap();

        let saved: Settings =
            serde_json::from_str(&fs::read_to_string(app.path(SETTINGS_PATH)).unwrap()).unwrap();
        assert_eq!(saved.workspace_path, "workspace/nested");
        assert!(app.path("workspace/nested").exists());
    }

    #[test]
    fn save_settings_rejects_absolute_workspace_outside_root() {
        let (_temp, app) = fixture();
        save_settings(&app, "global", r"C:\outside\workspace", false, 600).unwrap();

        let saved: Settings =
            serde_json::from_str(&fs::read_to_string(app.path(SETTINGS_PATH)).unwrap()).unwrap();
        assert_eq!(saved.workspace_path, "workspace");
    }

    #[test]
    fn save_settings_rejects_unknown_network_mode() {
        let (_temp, app) = fixture();
        let error = save_settings(&app, "unknown", "workspace", false, 600).unwrap_err();
        assert!(error.to_string().contains("未知网络模式"));
    }

    fn freebuff_patch_fixture() -> (tempfile::TempDir, AppState, ToolDefinition) {
        let (_temp, app) = fixture();
        let tool: ToolDefinition = serde_json::from_str(
            r#"{
            "id":"custom-freebuff", "name":"freebuff", "kind":"ai-cli",
            "required":false, "basePath":"tools/custom/custom-freebuff",
            "packageName":"freebuff", "binPaths":["node_modules/.bin/freebuff.cmd"],
            "install":{"type":"npm","dependsOn":["node"],"urls":{}}
        }"#,
        )
        .unwrap();
        let index = app.path(&tool.base_path).join("node_modules/freebuff");
        fs::create_dir_all(&index).unwrap();
        (_temp, app, tool)
    }

    #[test]
    fn freebuff_patch_skips_rewritten_releases_instead_of_failing() {
        let (_temp, app, tool) = freebuff_patch_fixture();
        let index_path = app
            .path(&tool.base_path)
            .join("node_modules/freebuff/index.js");
        // Simulates the rewritten 0.0.17x codebase: none of the old anchors.
        fs::write(&index_path, "const x = 1\n").unwrap();
        let result = patch_freebuff_index(&app, &tool).unwrap();
        let note = result.unwrap();
        assert!(note.contains("跳过"), "{note}");
        assert_eq!(fs::read_to_string(&index_path).unwrap(), "const x = 1\n");
    }

    #[test]
    fn freebuff_patch_still_applies_to_legacy_release() {
        let (_temp, app, tool) = freebuff_patch_fixture();
        let index_path = app
            .path(&tool.base_path)
            .join("node_modules/freebuff/index.js");
        fs::write(
            &index_path,
            r#"const zlib = require('zlib')
  res.on('data', (chunk) => { downloadedSize += chunk.length })
  await res.pipe(zlib.createGunzip())

  const tempBinaryPath = path.join(CONFIG.tempDownloadDir, CONFIG.binaryName)
async function checkForUpdates(runningProcess, exitListener) {
  try {
    if (true) {
            runningProcess.kill('SIGKILL')
    }
        runningProcess.kill('SIGTERM')
  } catch (error) {
    // Ignore update failures
  }
}"#,
        )
        .unwrap();
        let result = patch_freebuff_index(&app, &tool).unwrap();
        let note = result.unwrap();
        assert!(note.contains("stream pipeline patched"), "{note}");
        assert!(note.contains("update restart patched"), "{note}");
        let patched = fs::read_to_string(&index_path).unwrap();
        assert!(patched.contains("Portable AI Dev Kit stream patch"));
        assert!(patched.contains("Portable AI Dev Kit update restart patch"));
        // Idempotent: a second pass must not re-patch.
        let again = patch_freebuff_index(&app, &tool).unwrap().unwrap();
        assert!(again.contains("already present"), "{again}");
    }

    #[test]
    fn saved_timeout_survives_reload_and_old_settings_have_default() {
        let (_temp, app) = fixture();
        assert_eq!(load_settings(&app).unwrap().install_timeout, 600);
        save_settings(&app, "global", "workspace", false, 1200).unwrap();
        assert_eq!(load_settings(&app).unwrap().install_timeout, 1200);
        assert_eq!(get_dashboard(&app, false).unwrap().install_timeout, 1200);
        save_settings(&app, "global", "workspace", false, u64::MAX).unwrap();
        assert_eq!(load_settings(&app).unwrap().install_timeout, 3600);
    }

    #[test]
    fn stale_probe_preserves_concurrent_install_and_uninstall() {
        let (_temp, app) = fixture();
        update_state(&app, |state| {
            for id in ["node", "git"] {
                state.tools.insert(
                    id.into(),
                    PersistedToolState {
                        installed_version: Some("old".into()),
                        ..Default::default()
                    },
                );
            }
        })
        .unwrap();
        let original = load_state(&app).unwrap();
        let mut probed = original.clone();
        probed.tools.get_mut("node").unwrap().last_error = Some("stale probe error".into());
        let other_app = app.clone();
        std::thread::spawn(move || {
            update_state(&other_app, |state| {
                state.tools.get_mut("node").unwrap().installed_version = Some("new".into());
                state.tools.remove("git");
            })
            .unwrap()
        })
        .join()
        .unwrap();
        save_probe_state(&app, &original, &probed).unwrap();
        let saved = load_state(&app).unwrap();
        assert_eq!(
            saved.tools["node"].installed_version.as_deref(),
            Some("new")
        );
        assert_eq!(saved.tools["node"].last_error, None);
        assert!(!saved.tools.contains_key("git"));
    }

    #[test]
    fn forced_dashboard_includes_write_speed_diagnostic() {
        let (_temp, app) = fixture();
        assert!(!get_dashboard(&app, false)
            .unwrap()
            .health
            .checks
            .iter()
            .any(|check| check.id == "root-write-speed"));
        let health = get_dashboard(&app, true).unwrap().health;
        let speed = health
            .checks
            .iter()
            .find(|check| check.id == "root-write-speed")
            .unwrap();
        assert!(!speed.message.contains("inf"));
        assert!(!speed.message.contains("NaN"));
    }

    #[test]
    fn marketplace_tools_are_loaded_from_config() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MARKETPLACE_PATH),
            r#"{
              "tools": [
                {
                  "id": "node",
                  "name": "Node.js",
                  "description": "Portable Node runtime",
                  "packageName": "node",
                  "category": "Runtime",
                  "homepage": "https://nodejs.org"
                },
                {
                  "id": "freebuff",
                  "name": "freebuff",
                  "description": "AI CLI",
                  "packageName": "freebuff",
                  "category": "AI CLI",
                  "homepage": "https://example.invalid"
                }
              ]
            }"#,
        )
        .unwrap();

        let tools = get_marketplace_tools(&app).unwrap();
        assert_eq!(tools.len(), 2);
        assert!(tools
            .iter()
            .any(|tool| tool.id == "node" && tool.in_manifest));
        assert!(tools
            .iter()
            .any(|tool| tool.id == "freebuff" && !tool.in_manifest));
    }

    #[test]
    fn qoder_custom_tool_alias_uses_qodercli_package_and_binary() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(CUSTOM_TOOLS_PATH),
            r#"{"tools":[{
              "id":"custom-qoder",
              "name":"qoder",
              "kind":"ai-cli",
              "required":false,
              "basePath":"tools/custom/custom-qoder",
              "packageName":"qoder",
              "versionCommand":["node_modules/.bin/qoder.cmd","--version"],
              "hostVersionCommand":["qoder","--version"],
              "binPaths":["node_modules/.bin/qoder.cmd"],
              "runCommand":["node_modules/.bin/qoder.cmd"],
              "loginCommand":["node_modules/.bin/qoder.cmd"],
              "install":{"type":"npm","dependsOn":["node"]}
            }]}"#,
        )
        .unwrap();

        let manifest = load_manifest(&app).unwrap();
        let qoder = manifest
            .tools
            .iter()
            .find(|tool| tool.id == "custom-qoder")
            .expect("qoder tool missing");
        assert_eq!(qoder.package_name.as_deref(), Some("@qoder-ai/qodercli"));
        assert_eq!(
            qoder.bin_paths,
            vec!["node_modules/.bin/qodercli.cmd".to_string()]
        );
        assert_eq!(qoder.host_version_command[0], "qodercli");
    }

    #[test]
    fn add_custom_qoder_writes_qodercli_package_and_binary() {
        let (_temp, app) = fixture();
        let id = add_custom_tool(
            &app,
            "qoder".to_string(),
            "npm",
            Some("qoder".to_string()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(id, "custom-qoder");

        let raw = fs::read_to_string(app.path(CUSTOM_TOOLS_PATH)).unwrap();
        let custom: CustomToolsFile = serde_json::from_str(&raw).unwrap();
        let qoder = custom.tools.first().expect("qoder tool missing");
        assert_eq!(qoder.package_name.as_deref(), Some("@qoder-ai/qodercli"));
        assert_eq!(
            qoder.bin_paths,
            vec!["node_modules/.bin/qodercli.cmd".to_string()]
        );
        assert_eq!(qoder.host_version_command[0], "qodercli");
    }

    #[test]
    fn npm_entrypoint_uses_package_bin_not_package_name() {
        let (_temp, app) = fixture();
        let staging = app.path("staging-opencode");
        let package_dir = staging.join("node_modules/opencode-ai");
        fs::create_dir_all(staging.join("node_modules/.bin")).unwrap();
        fs::create_dir_all(&package_dir).unwrap();
        fs::write(
            package_dir.join("package.json"),
            r#"{"name":"opencode-ai","version":"1.17.18","bin":{"opencode":"./bin/opencode.exe"}}"#,
        )
        .unwrap();
        fs::write(staging.join("node_modules/.bin/opencode.cmd"), "@echo off").unwrap();

        let tool = ToolDefinition {
            id: "custom-opencode-ai".to_string(),
            name: "opencode-ai".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/custom/custom-opencode-ai".to_string(),
            package_name: Some("opencode-ai@latest".to_string()),
            version_command: vec![
                "node_modules/.bin/opencode-ai.cmd".to_string(),
                "--version".to_string(),
            ],
            host_version_command: vec!["opencode-ai".to_string(), "--version".to_string()],
            bin_paths: vec!["node_modules/.bin/opencode-ai.cmd".to_string()],
            run_command: vec!["node_modules/.bin/opencode-ai.cmd".to_string()],
            login_command: vec!["node_modules/.bin/opencode-ai.cmd".to_string()],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };

        let resolved = resolve_npm_tool_definition(&staging, &tool).unwrap();
        assert_eq!(
            resolved.version_command[0],
            "node_modules/.bin/opencode.cmd"
        );
        assert_eq!(resolved.host_version_command[0], "opencode");
        assert!(staging.join(&resolved.bin_paths[0]).exists());
    }

    #[test]
    fn npm_entrypoint_rejects_ambiguous_package_bins() {
        let (_temp, app) = fixture();
        let staging = app.path("staging-ambiguous");
        let package_dir = staging.join("node_modules/example-tool");
        fs::create_dir_all(&package_dir).unwrap();
        fs::write(
            package_dir.join("package.json"),
            r#"{"name":"example-tool","bin":{"first":"./first.js","second":"./second.js"}}"#,
        )
        .unwrap();

        let tool = ToolDefinition {
            id: "custom-example".to_string(),
            name: "example".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/custom/custom-example".to_string(),
            package_name: Some("example-tool".to_string()),
            version_command: vec![
                "node_modules/.bin/unknown.cmd".to_string(),
                "--version".to_string(),
            ],
            host_version_command: vec!["unknown".to_string(), "--version".to_string()],
            bin_paths: vec!["node_modules/.bin/unknown.cmd".to_string()],
            run_command: vec!["node_modules/.bin/unknown.cmd".to_string()],
            login_command: vec!["node_modules/.bin/unknown.cmd".to_string()],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };

        let error = resolve_npm_tool_definition(&staging, &tool).unwrap_err();
        assert!(error.to_string().contains("多个可执行入口"));
    }

    #[test]
    fn resolved_custom_npm_entrypoint_is_saved_for_future_launches() {
        let (_temp, app) = fixture();
        let original = ToolDefinition {
            id: "custom-opencode-ai".to_string(),
            name: "opencode-ai".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/custom/custom-opencode-ai".to_string(),
            package_name: Some("opencode-ai@latest".to_string()),
            version_command: vec![
                "node_modules/.bin/opencode-ai.cmd".to_string(),
                "--version".to_string(),
            ],
            host_version_command: vec!["opencode-ai".to_string(), "--version".to_string()],
            bin_paths: vec!["node_modules/.bin/opencode-ai.cmd".to_string()],
            run_command: vec!["node_modules/.bin/opencode-ai.cmd".to_string()],
            login_command: vec!["node_modules/.bin/opencode-ai.cmd".to_string()],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        fs::write(
            app.path(CUSTOM_TOOLS_PATH),
            serde_json::to_string(&CustomToolsFile {
                tools: vec![original.clone()],
            })
            .unwrap(),
        )
        .unwrap();

        let mut resolved = original;
        resolved.version_command[0] = "node_modules/.bin/opencode.cmd".to_string();
        resolved.host_version_command[0] = "opencode".to_string();
        resolved.bin_paths[0] = "node_modules/.bin/opencode.cmd".to_string();
        resolved.run_command[0] = "node_modules/.bin/opencode.cmd".to_string();
        resolved.login_command[0] = "node_modules/.bin/opencode.cmd".to_string();
        persist_custom_tool_definition(&app, &resolved).unwrap();

        let saved: CustomToolsFile =
            serde_json::from_str(&fs::read_to_string(app.path(CUSTOM_TOOLS_PATH)).unwrap())
                .unwrap();
        assert_eq!(
            saved.tools[0].version_command[0],
            "node_modules/.bin/opencode.cmd"
        );
    }

    #[test]
    fn health_omits_marketplace_config_check_when_valid() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MARKETPLACE_PATH),
            r#"{"tools":[{"id":"freebuff","name":"freebuff","description":"AI CLI","packageName":"freebuff","category":"AI CLI","homepage":"https://example.invalid"}]}"#,
        )
        .unwrap();

        let health = check_health(&app).unwrap();
        assert!(!health
            .checks
            .iter()
            .any(|check| check.id == "marketplace-config"));
    }

    #[test]
    fn dashboard_tolerates_invalid_marketplace_config() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MARKETPLACE_PATH),
            r#"{"tools":[{"id":"","name":"","description":"broken","packageName":"","category":"AI CLI","homepage":""}]}"#,
        )
        .unwrap();

        let dashboard = get_dashboard(&app, false).unwrap();
        let check = dashboard
            .health
            .checks
            .iter()
            .find(|check| check.id == "marketplace-config")
            .expect("marketplace check missing");
        assert_eq!(check.status, CheckStatus::Warning);
        assert!(check.message.contains("工具市场配置"));
    }

    #[test]
    fn health_omits_static_doc_and_template_checks() {
        let (_temp, app) = fixture();
        fs::remove_file(app.path("Start.cmd")).unwrap();
        fs::remove_file(app.path("Portable-AI-Dev-Kit.exe")).unwrap();
        let dashboard = get_dashboard(&app, false).unwrap();

        for obsolete_id in [
            "launcher-start",
            "readme-en",
            "readme-zh",
            "screenshot",
            "portable-exe",
            "config-manifest",
            "config-marketplace",
        ] {
            assert!(
                !dashboard
                    .health
                    .checks
                    .iter()
                    .any(|check| check.id == obsolete_id),
                "obsolete static check {obsolete_id} should be removed"
            );
        }
        assert!(dashboard
            .health
            .checks
            .iter()
            .any(|check| check.id == "root-writable"));
    }

    #[test]
    fn health_reports_stale_backups_and_disk_space() {
        let (_temp, app) = fixture();
        fs::create_dir_all(app.path("cache/extract/pi-backup")).unwrap();

        let dashboard = get_dashboard(&app, false).unwrap();
        let backup_check = dashboard
            .health
            .checks
            .iter()
            .find(|check| check.id == "stale-backups")
            .expect("stale backup warning missing");
        assert_eq!(backup_check.status, CheckStatus::Warning);
        assert!(backup_check.message.contains("pi-backup"));

        #[cfg(target_os = "windows")]
        {
            let space = dashboard
                .health
                .checks
                .iter()
                .find(|check| check.id == "disk-space")
                .expect("disk space check missing");
            assert!(space.message.contains("可用"));
        }
    }

    #[test]
    fn incremental_sync_and_diff_rollback_restore_exact_tree() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "pi".to_string(),
            name: "Pi Coding Agent".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/pi".to_string(),
            package_name: Some("@earendil-works/pi-coding-agent@latest".to_string()),
            version_command: vec![],
            host_version_command: vec![],
            bin_paths: vec![],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec![],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };

        let destination = app.path(&tool.base_path);
        fs::create_dir_all(destination.join("node_modules/unchanged")).unwrap();
        fs::create_dir_all(destination.join("node_modules/changed")).unwrap();
        fs::create_dir_all(destination.join("node_modules/removed")).unwrap();
        fs::write(destination.join("node_modules/unchanged/a.js"), "same").unwrap();
        fs::write(destination.join("node_modules/changed/b.js"), "old-b").unwrap();
        fs::write(destination.join("node_modules/removed/c.js"), "old-c").unwrap();

        let staging = create_host_staging_dir(&tool, "diff-sync-test").unwrap();
        fs::create_dir_all(staging.join("node_modules/unchanged")).unwrap();
        fs::create_dir_all(staging.join("node_modules/changed")).unwrap();
        fs::create_dir_all(staging.join("node_modules/added")).unwrap();
        fs::write(staging.join("node_modules/unchanged/a.js"), "same").unwrap();
        fs::write(staging.join("node_modules/changed/b.js"), "new-b").unwrap();
        fs::write(staging.join("node_modules/added/d.js"), "new-d").unwrap();

        let backup = app.path("cache/extract/pi-backup");
        incremental_sync_with_backup(&staging, &destination, &backup).unwrap();

        assert_eq!(
            fs::read_to_string(destination.join("node_modules/unchanged/a.js")).unwrap(),
            "same"
        );
        assert_eq!(
            fs::read_to_string(destination.join("node_modules/changed/b.js")).unwrap(),
            "new-b"
        );
        assert_eq!(
            fs::read_to_string(destination.join("node_modules/added/d.js")).unwrap(),
            "new-d"
        );
        assert!(!destination.join("node_modules/removed/c.js").exists());
        // Unchanged file must NOT be backed up.
        assert!(!backup.join("files/node_modules/unchanged/a.js").exists());
        assert!(backup.join("files/node_modules/changed/b.js").exists());
        assert!(backup.join("files/node_modules/removed/c.js").exists());

        // Rollback must restore removed & changed files and delete newly added files.
        rollback_staged_install(&app, &tool).unwrap();
        assert_eq!(
            fs::read_to_string(destination.join("node_modules/unchanged/a.js")).unwrap(),
            "same"
        );
        assert_eq!(
            fs::read_to_string(destination.join("node_modules/changed/b.js")).unwrap(),
            "old-b"
        );
        assert_eq!(
            fs::read_to_string(destination.join("node_modules/removed/c.js")).unwrap(),
            "old-c"
        );
        assert!(!destination.join("node_modules/added/d.js").exists());
        assert!(!backup.exists());

        let _ = remove_dir_all_retry(&staging);
    }

    #[test]
    fn freebuff_launcher_patch_guards_startup_and_adds_bin_cache() {
        let (_temp, app, tool) = freebuff_patch_fixture();
        let launcher_path = app
            .path(&tool.base_path)
            .join("node_modules/freebuff/launcher.js");
        fs::write(
            &launcher_path,
            r#"function createConfig() {
    return {
      requestTimeout: 20000,
      downloadRequestTimeout: 120000,
    }
  }
  async function getLatestVersion() {
    const res = await httpGet(`https://registry.npmjs.org/${packageName}/latest`)
  }
  async function ensureBinaryReady() {
    const currentVersion = getCurrentVersion()
  }
  function spawnInstalledBinary() {
      child = spawn(CONFIG.binaryPath, process.argv.slice(2), {
        stdio: 'inherit',
      })
  }
  async function main() {
    setTimeout(() => {
      checkForUpdates(child, exitListener)
    }, 100)
  }
"#,
        )
        .unwrap();

        let note = patch_freebuff_launcher_at_root(&app.path(&tool.base_path), "freebuff")
            .unwrap()
            .unwrap();
        assert!(
            note.contains("ensureBinaryReady startup guard patched"),
            "{note}"
        );
        assert!(
            note.contains("background checkForUpdates guard patched"),
            "{note}"
        );
        assert!(note.contains("local SSD binary cache patched"), "{note}");

        let patched = fs::read_to_string(&launcher_path).unwrap();
        assert!(patched.contains("requestTimeout: 300000,"));
        assert!(patched.contains("downloadRequestTimeout: 300000,"));
        assert!(patched.contains("PORTABLE_AI_DISABLE_AUTO_UPDATE"));
        assert!(patched.contains("PORTABLE_AI_DISABLE_BG_UPDATE"));
        assert!(patched.contains("PORTABLE_AI_BIN_CACHE_DIR"));
        assert!(patched.contains("NPM_CONFIG_REGISTRY"));

        // Idempotent second pass.
        let again = patch_freebuff_launcher_at_root(&app.path(&tool.base_path), "freebuff")
            .unwrap()
            .unwrap();
        assert!(again.contains("already present"), "{again}");
    }

    #[test]
    fn archive_version_matcher_identifies_installed_runtimes() {
        assert!(archive_matches_installed_version(
            "node-v24.11.1-win-x64.zip",
            "v24.11.1"
        ));
        assert!(archive_matches_installed_version(
            "mingit-2.53.0.2-64-bit.zip",
            "git version 2.53.0.windows.2"
        ));
        assert!(!archive_matches_installed_version(
            "node-v24.12.0-win-x64.zip",
            "v24.11.1"
        ));
    }

    #[test]
    fn npm_update_spec_appends_latest_only_when_unversioned() {
        assert_eq!(npm_update_spec("freebuff"), "freebuff@latest");
        assert_eq!(npm_update_spec("freebuff@latest"), "freebuff@latest");
        assert_eq!(npm_update_spec("freebuff@0.2.39"), "freebuff@0.2.39");
        assert_eq!(npm_update_spec("@openai/codex"), "@openai/codex@latest");
        assert_eq!(
            npm_update_spec("@openai/codex@latest"),
            "@openai/codex@latest"
        );
    }

    #[test]
    fn npm_tool_with_missing_declared_bin_target_is_marked_partial() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "pi".to_string(),
            name: "Pi Coding Agent".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/pi".to_string(),
            package_name: Some("@earendil-works/pi-coding-agent@latest".to_string()),
            version_command: vec![
                "node_modules/.bin/pi.cmd".to_string(),
                "--version".to_string(),
            ],
            host_version_command: vec!["pi".to_string(), "--version".to_string()],
            bin_paths: vec!["node_modules/.bin/pi.cmd".to_string()],
            run_command: vec!["node_modules/.bin/pi.cmd".to_string()],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        let base = app.path(&tool.base_path);
        fs::create_dir_all(base.join("node_modules/.bin")).unwrap();
        fs::write(base.join("node_modules/.bin/pi.cmd"), "@echo off").unwrap();
        let pkg_dir = base.join("node_modules/@earendil-works/pi-coding-agent");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(
            pkg_dir.join("package.json"),
            r#"{"name":"@earendil-works/pi-coding-agent","version":"1.10.0","bin":{"pi":"dist/bundle/cli.js"}}"#,
        )
        .unwrap();

        let mut state = ToolStateFile::default();
        let view = tool_view(&app, &tool, &mut state, false).unwrap();
        assert_eq!(view.status, ToolStatus::Partial);
        assert!(view
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("dist/bundle/cli.js"));
    }

    #[test]
    fn portable_bundle_pack_and_hydrate_round_trip() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "test-bundle-pi".to_string(),
            name: "Bundle Pi".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/test-bundle-pi".to_string(),
            package_name: Some("bundle-pi@latest".to_string()),
            version_command: vec!["node_modules/.bin/bundle-pi.cmd".to_string()],
            host_version_command: vec![],
            bin_paths: vec!["node_modules/.bin/bundle-pi.cmd".to_string()],
            run_command: vec!["node_modules/.bin/bundle-pi.cmd".to_string()],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec![],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };

        let staging = create_host_staging_dir(&tool, "bundle-roundtrip").unwrap();
        fs::create_dir_all(staging.join("node_modules/.bin")).unwrap();
        fs::create_dir_all(staging.join("node_modules/bundle-pi")).unwrap();
        fs::write(
            staging.join("node_modules/.bin/bundle-pi.cmd"),
            "@echo 2.5.0\r\n",
        )
        .unwrap();
        fs::write(
            staging.join("node_modules/bundle-pi/package.json"),
            r#"{"name":"bundle-pi","version":"2.5.0"}"#,
        )
        .unwrap();

        let base = app.path(&tool.base_path);
        fs::create_dir_all(&base).unwrap();
        let archive = base.join(PORTABLE_BUNDLE_ARCHIVE);
        pack_directory_to_tar_gz(&staging, &archive).unwrap();
        let archive_size = fs::metadata(&archive).unwrap().len();
        let meta = PortableBundleMeta {
            version: "2.5.0".to_string(),
            package_name: tool.package_name.clone(),
            file_count: 2,
            archive_size,
            bin_paths: tool.bin_paths.clone(),
        };
        fs::write(
            base.join(PORTABLE_BUNDLE_META),
            serde_json::to_string_pretty(&meta).unwrap(),
        )
        .unwrap();

        let mut state = ToolStateFile::default();
        let view = tool_view(&app, &tool, &mut state, false).unwrap();
        assert_eq!(view.status, ToolStatus::Ready);
        assert_eq!(view.installed_version.as_deref(), Some("2.5.0"));
        assert!(view.local_run_cache);

        // Hydrate from portable-bundle.tar.gz into host SSD run-cache.
        unregister_local_run_tool(&app, &tool.id);
        let hydrated = ensure_local_run_cache(&app, &tool).unwrap();
        assert!(hydrated.join("node_modules/.bin/bundle-pi.cmd").is_file());
        assert_eq!(
            read_run_cache_stamp(&hydrated).as_deref(),
            Some(bundle_stamp(&meta).as_str())
        );

        unregister_local_run_tool(&app, &tool.id);
        let _ = remove_dir_all_retry(&staging);
    }

    #[test]
    fn export_diagnostics_writes_markdown_report() {
        let (_temp, app) = fixture();
        fs::write(
            app.path(MARKETPLACE_PATH),
            r#"{"tools":[{"id":"freebuff","name":"freebuff","description":"AI CLI","packageName":"freebuff","category":"AI CLI","homepage":"https://example.invalid"}]}"#,
        )
        .unwrap();

        let report = export_diagnostics(&app).unwrap();
        let content = fs::read_to_string(report.path).unwrap();
        assert!(content.contains("# Portable AI Dev Kit Diagnostics"));
        assert!(content.contains("## Health"));
        assert!(content.contains("## Tools"));
        assert!(content.contains("freebuff"));
    }

    #[test]
    fn missing_marketplace_config_returns_empty_list() {
        let (_temp, app) = fixture();
        let tools = get_marketplace_tools(&app).unwrap();
        assert!(!tools.is_empty());
        assert!(tools.iter().any(|tool| tool.id == "qoder"));
    }

    #[test]
    fn missing_marketplace_config_uses_embedded_fallback_without_warning() {
        let (_temp, app) = fixture();
        let dashboard = get_dashboard(&app, false).unwrap();
        assert!(!dashboard
            .health
            .checks
            .iter()
            .any(|check| check.id == "marketplace-config"));
    }

    #[test]
    fn discover_returns_manifest_root_not_nested_candidate() {
        let (temp, _app) = fixture();
        let nested = temp.path().join("src-tauri").join("target").join("release");
        fs::create_dir_all(&nested).unwrap();
        let found = find_manifest_root(&nested).unwrap();
        assert_eq!(found, temp.path());
    }

    #[test]
    fn strip_terminal_escapes_removes_ansi_and_cr() {
        // SGR color codes, an OSC title sequence, a stray ESC X, and a \r
        // progress redraw — all should vanish, leaving Chinese chars intact.
        let raw =
            "\u{1b}[32m installed\u{1b}[0m\r\nadded 5 packages\r\u{1b}]0;title\u{07}\u{1b}M中文";
        let cleaned = strip_terminal_escapes(raw);
        assert_eq!(cleaned, " installed\nadded 5 packages中文");
    }

    #[test]
    fn npm_install_failure_preserves_existing_install_via_rollback() {
        // swap_staged_install_into_place must restore the previous install when the
        // final move fails. We force a failure by moving the staging tree out
        // from under the swap call so fs::rename(staging, destination) hits a
        // "file not found" error, exercising the rollback branch.
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "claude".to_string(),
            name: "Claude Code".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/claude".to_string(),
            package_name: Some("@anthropic-ai/claude-code@latest".to_string()),
            version_command: vec![],
            host_version_command: vec![],
            bin_paths: vec![],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };

        // Existing install on the portable (temp) drive.
        let destination = app.path(&tool.base_path);
        fs::create_dir_all(destination.join("node_modules")).unwrap();
        fs::write(destination.join("node_modules").join("marker.txt"), "old").unwrap();

        // Staging tree on local temp.
        let staging = env::temp_dir()
            .join("portable-ai-dev-kit")
            .join("npm-staging-test-rollback");
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(staging.join("node_modules")).unwrap();

        // Move staging out of the way so swap's rename fails after the
        // existing install has been preserved to backup.
        let moved_staging = env::temp_dir()
            .join("portable-ai-dev-kit")
            .join("npm-staging-moved-rollback");
        let _ = fs::remove_dir_all(&moved_staging);
        fs::rename(&staging, &moved_staging).unwrap();

        let result = swap_staged_install_into_place(&app, &tool, &staging);
        assert!(result.is_err(), "swap should fail when rename is blocked");

        // Rollback restored the original install tree.
        assert!(
            destination.is_dir(),
            "destination should be restored as a dir"
        );
        let marker = destination.join("node_modules").join("marker.txt");
        assert!(
            marker.exists(),
            "previous install content must survive rollback"
        );
        assert_eq!(fs::read_to_string(&marker).unwrap(), "old");

        // No dangling backup left.
        let backup = app.path("cache/extract/claude-backup");
        assert!(
            !backup.exists(),
            "backup must be cleaned up on rollback path"
        );
        let _ = fs::remove_dir_all(&moved_staging);
    }

    #[test]
    fn npm_staging_swap_keeps_backup_until_commit() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "codex".to_string(),
            name: "Codex CLI".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/codex".to_string(),
            package_name: Some("@openai/codex@latest".to_string()),
            version_command: vec![],
            host_version_command: vec![],
            bin_paths: vec![],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };

        // Pretend an old install exists.
        let destination = app.path(&tool.base_path);
        fs::create_dir_all(destination.join("node_modules/.old")).unwrap();

        // Build a staging dir that looks like a fresh install.
        let staging = env::temp_dir()
            .join("portable-ai-dev-kit")
            .join("npm-staging-test-success");
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(staging.join("node_modules/.bin")).unwrap();
        fs::write(staging.join("node_modules/.bin").join("codex.cmd"), "new").unwrap();

        swap_staged_install_into_place(&app, &tool, &staging).unwrap();

        // New tree is in place at destination.
        let new_bin = destination.join("node_modules/.bin/codex.cmd");
        assert!(
            new_bin.exists(),
            "new install must be at the tool base path"
        );
        assert_eq!(fs::read_to_string(&new_bin).unwrap(), "new");
        // Old content is gone (it was moved to backup, then backup removed).
        assert!(!destination.join("node_modules/.old").exists());

        let backup = app.path("cache/extract/codex-backup");
        assert!(
            backup.exists(),
            "backup must remain until final probe passes"
        );

        commit_staged_install(&app, &tool).unwrap();
        assert!(!backup.exists(), "backup must be removed only after commit");
    }

    #[test]
    fn npm_post_deploy_probe_failure_restores_previous_install() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "opencode".to_string(),
            name: "OpenCode".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/opencode".to_string(),
            package_name: Some("opencode-ai@latest".to_string()),
            version_command: vec![],
            host_version_command: vec![],
            bin_paths: vec![],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec!["node".to_string()],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        let destination = app.path(&tool.base_path);
        fs::create_dir_all(destination.join("node_modules")).unwrap();
        fs::write(destination.join("node_modules/marker.txt"), "old").unwrap();

        let staging = env::temp_dir()
            .join("portable-ai-dev-kit")
            .join("npm-staging-test-post-probe-rollback");
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(staging.join("node_modules")).unwrap();
        fs::write(staging.join("node_modules/marker.txt"), "new").unwrap();

        swap_staged_install_into_place(&app, &tool, &staging).unwrap();
        rollback_staged_install(&app, &tool).unwrap();

        assert_eq!(
            fs::read_to_string(destination.join("node_modules/marker.txt")).unwrap(),
            "old"
        );
        assert!(!app.path("cache/extract/opencode-backup").exists());
    }

    #[test]
    fn portable_binary_crash_signatures_are_detected() {
        let sample = r#"panic(main thread): sentinel mismatch: expected 0, found 7
oh no: Bun has crashed. This indicates a bug in Bun, not your code."#;
        assert!(looks_like_portable_binary_crash(sample));
        assert!(looks_like_portable_binary_crash(
            "This version of F:\\BXAI\\tools\\opencode.exe is not compatible with the version of Windows you're running."
        ));
        assert!(looks_like_portable_binary_crash(
            r#"unexpected fault address 0xffffffffffffffff
fatal error: fault
[signal 0xc0000005 code=0x0 addr=0xffffffffffffffff pc=0x140013cdf]
internal/runtime/maps.memHashAES()"#
        ));
        assert!(!looks_like_portable_binary_crash(
            "fatal error: fault while parsing a user configuration"
        ));
        assert!(!looks_like_portable_binary_crash("npm ERR! code ETARGET"));
    }

    #[test]
    fn powershell_script_staging_is_created_outside_the_portable_root() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "antigravity".to_string(),
            name: "Antigravity CLI".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/antigravity".to_string(),
            package_name: None,
            version_command: vec!["agy.exe".to_string(), "--version".to_string()],
            host_version_command: vec!["agy".to_string(), "--version".to_string()],
            bin_paths: vec!["agy.exe".to_string()],
            run_command: vec!["agy.exe".to_string()],
            login_command: vec!["agy.exe".to_string(), "login".to_string()],
            install: InstallDefinition {
                install_type: InstallType::PowershellScript,
                depends_on: vec![],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: Some("https://example.invalid/install.ps1".to_string()),
                script_args: vec![],
                sha256: None,
            },
        };

        let staging = create_host_staging_dir(&tool, "script-staging").unwrap();
        assert!(staging.starts_with(env::temp_dir()));
        assert!(!staging.starts_with(&app.root));
        assert!(staging.is_dir());
        assert!(staging
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("antigravity-")));
        remove_dir_all_retry(&staging).unwrap();
    }

    #[test]
    fn powershell_script_staging_can_become_a_local_run_cache() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "test-antigravity-script".to_string(),
            name: "Antigravity CLI".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/antigravity".to_string(),
            package_name: None,
            version_command: vec!["agy.exe".to_string(), "--version".to_string()],
            host_version_command: vec!["agy".to_string(), "--version".to_string()],
            bin_paths: vec!["agy.exe".to_string()],
            run_command: vec!["agy.exe".to_string()],
            login_command: vec!["agy.exe".to_string(), "login".to_string()],
            install: InstallDefinition {
                install_type: InstallType::PowershellScript,
                depends_on: vec![],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: Some("https://example.invalid/install.ps1".to_string()),
                script_args: vec![],
                sha256: None,
            },
        };
        let staging = create_host_staging_dir(&tool, "script-staging-test").unwrap();
        fs::write(staging.join("agy.exe"), "verified").unwrap();

        let cache = prepare_local_run_cache(&app, &tool, Some(&staging)).unwrap();
        register_local_run_tool(&app, &tool).unwrap();

        assert_eq!(
            fs::read_to_string(cache.join("agy.exe")).unwrap(),
            "verified"
        );
        assert_eq!(read_run_cache_stamp(&cache).as_deref(), Some("unknown"));
        assert!(is_local_run_tool(&app, "test-antigravity-script"));
        assert_eq!(
            resolve_tool_relative(&app, &tool, "agy.exe"),
            cache.join("agy.exe")
        );

        unregister_local_run_tool(&app, "test-antigravity-script");
    }

    #[test]
    fn local_run_registry_round_trips() {
        let (_temp, app) = fixture();
        let tool = ToolDefinition {
            id: "custom-opencode".to_string(),
            name: "OpenCode".to_string(),
            kind: ToolKind::AiCli,
            required: false,
            base_path: "tools/custom/custom-opencode".to_string(),
            package_name: Some("opencode-ai@1.2.3".to_string()),
            version_command: vec![],
            host_version_command: vec![],
            bin_paths: vec!["node_modules/.bin/opencode.cmd".to_string()],
            run_command: vec![],
            login_command: vec![],
            install: InstallDefinition {
                install_type: InstallType::Npm,
                depends_on: vec![],
                archive_name: None,
                installer_type: None,
                urls: BTreeMap::new(),
                script_url: None,
                script_args: vec![],
                sha256: None,
            },
        };
        let pkg = app
            .path(&tool.base_path)
            .join("node_modules/opencode-ai/package.json");
        fs::create_dir_all(pkg.parent().unwrap()).unwrap();
        fs::write(&pkg, r#"{"name":"opencode-ai","version":"1.2.3"}"#).unwrap();

        register_local_run_tool(&app, &tool).unwrap();
        assert!(is_local_run_tool(&app, "custom-opencode"));
        let registry = load_local_run_registry(&app);
        assert_eq!(
            registry
                .tools
                .get("custom-opencode")
                .map(|e| e.source_version.as_str()),
            Some("1.2.3")
        );
        unregister_local_run_tool(&app, "custom-opencode");
        assert!(!is_local_run_tool(&app, "custom-opencode"));
    }

    #[test]
    fn marketplace_install_timeout_uses_requested_value_with_bounds() {
        assert_eq!(marketplace_install_timeout(Some(30)).as_secs(), 60);
        assert_eq!(marketplace_install_timeout(Some(900)).as_secs(), 900);
        assert_eq!(marketplace_install_timeout(Some(7200)).as_secs(), 3600);
        assert_eq!(marketplace_install_timeout(None), NPM_INSTALL_TIMEOUT);
    }

    #[test]
    fn probe_write_speed_returns_ok_on_fast_disk() {
        let (_temp, app) = fixture();
        // force=true triggers the probe
        let check = probe_write_speed(&app, true).expect("probe should return a check");
        assert_eq!(check.id, "root-write-speed");
        assert!(
            check.status == CheckStatus::Ok || check.status == CheckStatus::Warning,
            "fast disk should not error: {:?}",
            check.status
        );
        assert!(!check.message.is_empty());
    }

    #[test]
    fn probe_write_speed_skipped_when_not_forced() {
        let (_temp, app) = fixture();
        let result = probe_write_speed(&app, false);
        assert!(
            result.is_none(),
            "probe should return None when force=false"
        );
    }
}
