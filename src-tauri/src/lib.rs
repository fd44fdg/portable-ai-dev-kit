mod operations;
mod portable;
#[cfg(target_os = "windows")]
mod process_job;

use portable::{
    bootstrap_kit, check_health, export_diagnostics, get_dashboard, get_marketplace_tools,
    login_tool as open_tool_login, run_tool, tool_action, AppError, AppState, Dashboard,
    DiagnosticsReport, HealthReport, MarketplaceTool, ToolActionRequest, ToolCommandResult,
};
use serde::Serialize;
use std::env;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AddCustomToolResult {
    dashboard: Dashboard,
    new_tool_id: String,
}

#[tauri::command]
async fn bootstrap(force: Option<bool>) -> Result<Dashboard, AppError> {
    tokio::task::spawn_blocking(move || -> Result<Dashboard, AppError> {
        let app = AppState::discover()?;
        bootstrap_kit(&app)?;
        get_dashboard(&app, force.unwrap_or(false))
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn dashboard(force: Option<bool>) -> Result<Dashboard, AppError> {
    tokio::task::spawn_blocking(move || -> Result<Dashboard, AppError> {
        let app = AppState::discover()?;
        get_dashboard(&app, force.unwrap_or(false))
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn health() -> Result<HealthReport, AppError> {
    tokio::task::spawn_blocking(|| -> Result<HealthReport, AppError> {
        let app = AppState::discover()?;
        check_health(&app)
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn export_diagnostics_report() -> Result<DiagnosticsReport, AppError> {
    tokio::task::spawn_blocking(|| -> Result<DiagnosticsReport, AppError> {
        let app = AppState::discover()?;
        export_diagnostics(&app)
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn install_tool(
    tool_id: String,
    timeout_secs: Option<u64>,
    operation_id: Option<String>,
) -> Result<ToolCommandResult, AppError> {
    let operation = operations::Operation::register(operation_id)?;
    tokio::task::spawn_blocking(move || -> Result<ToolCommandResult, AppError> {
        operation.run(|| {
            let app = AppState::discover()?;
            let request = ToolActionRequest::new(tool_id, "install");
            let request = if let Some(s) = timeout_secs {
                request.with_timeout(s)
            } else {
                request
            };
            tool_action(&app, request)
        })
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn uninstall_tool(tool_id: String) -> Result<ToolCommandResult, AppError> {
    tokio::task::spawn_blocking(move || -> Result<ToolCommandResult, AppError> {
        let app = AppState::discover()?;
        tool_action(&app, ToolActionRequest::new(tool_id, "uninstall"))
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn update_tool(
    tool_id: String,
    timeout_secs: Option<u64>,
    operation_id: Option<String>,
) -> Result<ToolCommandResult, AppError> {
    let operation = operations::Operation::register(operation_id)?;
    tokio::task::spawn_blocking(move || -> Result<ToolCommandResult, AppError> {
        operation.run(|| {
            let app = AppState::discover()?;
            let request = ToolActionRequest::new(tool_id, "update");
            let request = if let Some(s) = timeout_secs {
                request.with_timeout(s)
            } else {
                request
            };
            tool_action(&app, request)
        })
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn launch_tool(
    tool_id: String,
    workspace_dir: Option<String>,
) -> Result<ToolCommandResult, AppError> {
    tokio::task::spawn_blocking(move || -> Result<ToolCommandResult, AppError> {
        let app = AppState::discover()?;
        run_tool(&app, &tool_id, workspace_dir)
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn login_tool(
    tool_id: String,
    workspace_dir: Option<String>,
) -> Result<ToolCommandResult, AppError> {
    tokio::task::spawn_blocking(move || -> Result<ToolCommandResult, AppError> {
        let app = AppState::discover()?;
        open_tool_login(&app, &tool_id, workspace_dir)
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn select_workspace_dialog(default_dir: Option<String>) -> Result<Option<String>, AppError> {
    // rfd on Windows requires COM/STA initialization on the calling thread.
    // tokio's blocking pool reuses threads, so the COM state is unpredictable.
    // Spawn a fresh OS thread so rfd can manage COM init from a clean slate.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut dialog = rfd::FileDialog::new().set_title("选择 AI CLI 工作目录");
        if let Some(dir) = default_dir {
            dialog = dialog.set_directory(dir);
        }
        let result = dialog.pick_folder().map(|path| path.display().to_string());
        let _ = tx.send(result);
    });
    tokio::task::spawn_blocking(move || rx.recv().unwrap_or(None))
        .await
        .map(Ok)
        .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn add_custom_tool(
    name: String,
    install_type: String,
    package_name: Option<String>,
    script_url: Option<String>,
    bin_name: Option<String>,
) -> Result<AddCustomToolResult, AppError> {
    tokio::task::spawn_blocking(move || -> Result<AddCustomToolResult, AppError> {
        let app = AppState::discover()?;
        let new_tool_id = portable::add_custom_tool(
            &app,
            name,
            &install_type,
            package_name,
            script_url,
            bin_name,
        )?;
        let dashboard = get_dashboard(&app, false)?;
        Ok(AddCustomToolResult {
            dashboard,
            new_tool_id,
        })
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn delete_custom_tool(tool_id: String) -> Result<Dashboard, AppError> {
    tokio::task::spawn_blocking(move || -> Result<Dashboard, AppError> {
        let app = AppState::discover()?;
        portable::delete_custom_tool(&app, tool_id)?;
        get_dashboard(&app, false)
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn save_settings(
    network_mode: String,
    workspace_path: String,
    auto_open_workspace: bool,
    install_timeout: Option<u64>,
) -> Result<(), AppError> {
    tokio::task::spawn_blocking(move || -> Result<(), AppError> {
        let app = AppState::discover()?;
        let timeout = install_timeout.unwrap_or(portable::load_settings(&app)?.install_timeout);
        portable::save_settings(
            &app,
            &network_mode,
            &workspace_path,
            auto_open_workspace,
            timeout,
        )
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn marketplace_tools() -> Result<Vec<MarketplaceTool>, AppError> {
    tokio::task::spawn_blocking(|| -> Result<Vec<MarketplaceTool>, AppError> {
        let app = AppState::discover()?;
        get_marketplace_tools(&app)
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
async fn install_marketplace_tool(
    id: String,
    name: String,
    package_name: String,
    timeout_secs: Option<u64>,
    operation_id: Option<String>,
) -> Result<ToolCommandResult, AppError> {
    let operation = operations::Operation::register(operation_id)?;
    tokio::task::spawn_blocking(move || -> Result<ToolCommandResult, AppError> {
        operation.run(|| {
            let app = AppState::discover()?;
            portable::install_marketplace_tool(&app, id, name, package_name, timeout_secs)
        })
    })
    .await
    .map_err(|e| AppError::Message(format!("Task join error: {}", e)))?
}

#[tauri::command]
fn cancel_operation(operation_id: String) -> bool {
    operations::cancel(&operation_id)
}

pub fn run() {
    if run_headless_command_or_exit() {
        return;
    }

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            bootstrap,
            dashboard,
            health,
            export_diagnostics_report,
            install_tool,
            uninstall_tool,
            update_tool,
            cancel_operation,
            launch_tool,
            login_tool,
            select_workspace_dialog,
            add_custom_tool,
            delete_custom_tool,
            save_settings,
            marketplace_tools,
            install_marketplace_tool
        ])
        .run(tauri::generate_context!())
        .expect("failed to run Portable AI Dev Kit");
}

fn run_headless_command_or_exit() -> bool {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        return false;
    };

    let result = match command {
        "--health-check" => run_headless_health_check(),
        "--export-diagnostics" => run_headless_diagnostics_export(),
        "--install-tool" => run_headless_tool_action(args.get(1).map(String::as_str), "install"),
        "--update-tool" => run_headless_tool_action(args.get(1).map(String::as_str), "update"),
        _ => return false,
    };

    if let Err(error) = result {
        eprintln!("{}", error);
        std::process::exit(1);
    }
    true
}

fn run_headless_health_check() -> Result<(), AppError> {
    let app = AppState::discover()?;
    bootstrap_kit(&app)?;
    let report = check_health(&app)?;
    println!("health={:?} checks={}", report.summary, report.checks.len());
    for check in &report.checks {
        println!("[{:?}] {}: {}", check.status, check.id, check.message);
    }
    Ok(())
}

fn run_headless_diagnostics_export() -> Result<(), AppError> {
    let app = AppState::discover()?;
    let report = export_diagnostics(&app)?;
    println!("diagnostics={}", report.path);
    Ok(())
}

fn run_headless_tool_action(tool_id: Option<&str>, action: &str) -> Result<(), AppError> {
    let tool_id = tool_id
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::Message(format!("--{}-tool 需要提供工具 id", action)))?;
    let app = AppState::discover()?;
    let result = tool_action(&app, ToolActionRequest::new(tool_id.to_string(), action))?;
    println!(
        "tool={} action={} success={} message={}",
        result.tool_id, result.action, result.success, result.message
    );
    if !result.output.trim().is_empty() {
        println!("{}", result.output);
    }
    if result.success {
        Ok(())
    } else {
        Err(AppError::Message(result.message))
    }
}
