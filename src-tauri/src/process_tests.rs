#![cfg(target_os = "windows")]

use super::*;
use crate::operations::{self, Operation};
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

fn operation_id(temp: &tempfile::TempDir) -> String {
    format!(
        "process-test-{}",
        temp.path().file_name().unwrap().to_string_lossy()
    )
}

fn powershell_script(path: &Path) -> Command {
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ]);
    command.arg(path);
    command
}

// Record only processes created by this test, and clean up even on assertion
// failure. The scripts also exit on their own after 45 seconds as a fallback.
struct ProcessGuard(Vec<u32>);

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        for pid in &self.0 {
            let _ = Command::new("taskkill.exe")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .output();
        }
    }
}

fn assert_processes_exited(pids: &[u32]) {
    let ids = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command"]);
    command.arg(format!(
        "$remaining = Get-Process -Id {} -ErrorAction SilentlyContinue; if ($remaining) {{ exit 1 }}; exit 0",
        ids
    ));
    let output = run_command_with_timeout(command, Duration::from_secs(10)).unwrap();
    assert!(output.status.success(), "test process still alive: {}", ids);
}

#[test]
fn cancellation_terminates_real_process_and_descendant() {
    let temp = tempfile::tempdir().unwrap();
    let child_pid_path = temp.path().join("child.pid");
    let parent_pid_path = temp.path().join("parent.pid");
    let script = temp.path().join("parent.ps1");
    fs::write(&script, format!(
        "[IO.File]::WriteAllText('{}', [string]$PID)\n\
         $child = Start-Process powershell.exe -WindowStyle Hidden -PassThru -ArgumentList '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 45'\n\
         [IO.File]::WriteAllText('{}', [string]$child.Id)\n\
         Start-Sleep -Seconds 45\n",
        escape_single_quote(&display_path(&parent_pid_path)),
        escape_single_quote(&display_path(&child_pid_path)),
    )).unwrap();
    let id = operation_id(&temp);
    let operation = Operation::register(Some(id.clone())).unwrap();
    let worker = std::thread::spawn(move || {
        operation
            .run(|| run_command_with_timeout(powershell_script(&script), Duration::from_secs(20)))
    });
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    let mut pids = ProcessGuard(Vec::new());
    while Instant::now() < ready_deadline {
        pids.0 = [&parent_pid_path, &child_pid_path]
            .iter()
            .filter_map(|path| fs::read_to_string(path).ok()?.trim().parse().ok())
            .collect();
        if pids.0.len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let cancellation_start = Instant::now();
    let accepted = operations::cancel(&id);
    let output = worker.join().unwrap();
    assert_eq!(
        pids.0.len(),
        2,
        "parent and descendant must start before cancellation"
    );
    assert!(accepted);
    assert!(output.is_none());
    assert!(cancellation_start.elapsed() < Duration::from_secs(10));
    assert_processes_exited(&pids.0);
}

#[test]
fn timeout_terminates_real_process() {
    let temp = tempfile::tempdir().unwrap();
    let pid_path = temp.path().join("timeout.pid");
    let script = temp.path().join("timeout.ps1");
    fs::write(
        &script,
        format!(
            "[IO.File]::WriteAllText('{}', [string]$PID)\nStart-Sleep -Seconds 45\n",
            escape_single_quote(&display_path(&pid_path)),
        ),
    )
    .unwrap();
    let started = Instant::now();
    let output = run_command_with_timeout(powershell_script(&script), Duration::from_secs(5));
    let pids = ProcessGuard(vec![fs::read_to_string(pid_path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()]);
    assert!(output.is_none());
    assert!(started.elapsed() < Duration::from_secs(12));
    assert_processes_exited(&pids.0);
}

fn inherited_pipe_descendant_is_stopped(cancel: bool) {
    let temp = tempfile::tempdir().unwrap();
    let child_pid = temp.path().join("orphan-child.pid");
    let parent_pid = temp.path().join("exited-parent.pid");
    let child_script = temp.path().join("child.ps1");
    let parent_script = temp.path().join("parent.ps1");
    fs::write(
        &child_script,
        format!(
            "[IO.File]::WriteAllText('{}', [string]$PID)\nStart-Sleep -Seconds 45\n",
            escape_single_quote(&display_path(&child_pid)),
        ),
    )
    .unwrap();
    fs::write(
        &parent_script,
        format!(
            "[IO.File]::WriteAllText('{}', [string]$PID)\n\
         $start = New-Object System.Diagnostics.ProcessStartInfo\n\
         $start.FileName = 'powershell.exe'\n\
         $start.Arguments = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"{}\"'\n\
         $start.UseShellExecute = $false\n\
         [Diagnostics.Process]::Start($start) | Out-Null\nexit 0\n",
            escape_single_quote(&display_path(&parent_pid)),
            escape_single_quote(&display_path(&child_script)),
        ),
    )
    .unwrap();
    let id = operation_id(&temp);
    let operation = Operation::register(Some(id.clone())).unwrap();
    let started = Instant::now();
    let worker = std::thread::spawn(move || {
        operation.run(|| {
            run_command_with_timeout(
                powershell_script(&parent_script),
                Duration::from_secs(if cancel { 20 } else { 6 }),
            )
        })
    });
    let mut pids = ProcessGuard(Vec::new());
    while started.elapsed() < Duration::from_secs(10) {
        pids.0 = [&parent_pid, &child_pid]
            .iter()
            .filter_map(|path| fs::read_to_string(path).ok()?.trim().parse().ok())
            .collect();
        if pids.0.len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if pids.0.len() == 2 {
        assert_processes_exited(&pids.0[..1]);
    }
    let accepted = !cancel || operations::cancel(&id);
    let output = worker.join().unwrap();
    assert_eq!(pids.0.len(), 2, "both processes must start");
    assert!(
        accepted,
        "the operation must remain cancellable while draining inherited pipes"
    );
    assert!(
        output.is_none(),
        "inherited stdout must not hide cancellation or timeout"
    );
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_processes_exited(&pids.0);
}

#[test]
fn cancellation_after_parent_exit_stops_inherited_pipe_descendant() {
    inherited_pipe_descendant_is_stopped(true);
}

#[test]
fn timeout_after_parent_exit_stops_inherited_pipe_descendant() {
    inherited_pipe_descendant_is_stopped(false);
}

// robocopy misparses the `\\?\` extended prefix on some volumes (error 53),
// so copy_with_robocopy must strip it. Feed it extended-prefixed paths to
// prove the strip happens before the real robocopy invocation.
fn with_extended_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if raw.starts_with(r"\\?\") {
        path.to_path_buf()
    } else {
        PathBuf::from(format!(r"\\?\{raw}"))
    }
}

#[test]
fn robocopy_copies_real_directory_tree() {
    let temp = tempfile::tempdir().unwrap();
    let source = with_extended_prefix(&temp.path().join("source"));
    let destination = with_extended_prefix(&temp.path().join("destination"));
    fs::create_dir_all(source.join("nested")).unwrap();
    fs::write(source.join("nested/package.txt"), "verified package").unwrap();
    Operation::register(None).unwrap().run(|| {
        operations::set_timeout(Duration::from_secs(10));
        copy_with_robocopy(&source, &destination).unwrap();
    });
    assert_eq!(
        fs::read_to_string(destination.join("nested/package.txt")).unwrap(),
        "verified package"
    );
}

fn transaction_fixture(temp: &tempfile::TempDir) -> (AppState, ToolDefinition, PathBuf) {
    let app = AppState {
        root: temp.path().to_path_buf(),
    };
    let tool: ToolDefinition = serde_json::from_str(
        r#"{
        "id":"process-test", "name":"Process test", "kind":"runtime",
        "required":false, "basePath":"apps/process-test",
        "versionCommand":["tool.exe","--version"], "binPaths":["tool.exe"],
        "install":{"type":"archive","archiveName":"tool.tar","urls":{}}
    }"#,
    )
    .unwrap();
    let backup = app.path("cache/extract/process-test-backup");
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("package.txt"), "previous installation").unwrap();
    let destination = app.path(&tool.base_path);
    fs::create_dir_all(&destination).unwrap();
    fs::write(destination.join("package.txt"), "partial installation").unwrap();
    (app, tool, destination)
}

#[test]
fn robocopy_deadline_failure_rolls_back_previous_installation() {
    let temp = tempfile::tempdir().unwrap();
    let (app, tool, destination) = transaction_fixture(&temp);
    let source = temp.path().join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("locked.txt"), "new package").unwrap();
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(source.join("locked.txt"))
        .unwrap();
    Operation::register(None).unwrap().run(|| {
        operations::set_timeout(Duration::from_millis(500));
        let error = copy_with_robocopy(&source, &destination).unwrap_err();
        assert!(error.to_string().contains("超时"), "{}", error);
        let error = rollback_install_error(&app, &tool, error);
        assert!(!error.to_string().contains("回滚失败"), "{}", error);
        assert_eq!(
            fs::read_to_string(destination.join("package.txt")).unwrap(),
            "previous installation"
        );
        assert!(!app.path("cache/extract/process-test-backup").exists());
    });
}

#[test]
fn robocopy_cancellation_rolls_back_previous_installation() {
    let temp = tempfile::tempdir().unwrap();
    let (app, tool, destination) = transaction_fixture(&temp);
    let source = temp.path().join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("locked.txt"), "new package").unwrap();
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(source.join("locked.txt"))
        .unwrap();
    let id = operation_id(&temp);
    let operation = Operation::register(Some(id.clone())).unwrap();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        operations::cancel(&id)
    });
    operation.run(|| {
        operations::set_timeout(Duration::from_secs(10));
        let error = copy_with_robocopy(&source, &destination).unwrap_err();
        assert!(error.to_string().contains("取消"), "{}", error);
        let error = rollback_install_error(&app, &tool, error);
        assert!(!error.to_string().contains("回滚失败"), "{}", error);
        assert_eq!(
            fs::read_to_string(destination.join("package.txt")).unwrap(),
            "previous installation"
        );
        assert!(!app.path("cache/extract/process-test-backup").exists());
    });
    assert!(canceller.join().unwrap());
}

#[test]
fn cancellation_before_commit_restores_previous_installation() {
    let temp = tempfile::tempdir().unwrap();
    let (app, tool, destination) = transaction_fixture(&temp);
    let id = operation_id(&temp);
    Operation::register(Some(id.clone())).unwrap().run(|| {
        assert!(operations::cancel(&id));
        let error = commit_staged_install(&app, &tool).unwrap_err();
        assert!(error.to_string().contains("取消"), "{}", error);
        assert_eq!(
            fs::read_to_string(destination.join("package.txt")).unwrap(),
            "previous installation"
        );
        assert!(!app.path("cache/extract/process-test-backup").exists());
    });
}
