# Portable Runtime Contract

## Scenario 1: Verified Tool Fallback & Portable Bundle Host Run Cache

### 1. Scope / Trigger

- Applies to NPM and PowerShell-script AI CLI tools installed in `src-tauri/src/portable.rs`:
  1. **Fallback path**: When a command succeeds from host-local staging but fails after deployment to a removable drive with a recognized portable-media crash signature.
  2. **Portable Bundle Mode**: When a cross-volume npm tool exceeds `BUNDLE_FILE_THRESHOLD` (80 files, e.g., Pi Coding Agent with 16k+ files), it is packed into `portable-bundle.tar.gz` + `portable-bundle.json` on the removable drive and executed from the host SSD run-cache (`%LOCALAPPDATA%\Portable-AI-Dev-Kit\run-cache\<tool-id>`).
- Never promote a corrupted removable-drive copy whose hashes drift on repeated reads; always source from verified staging or a signed/verified archive.

### 2. Signatures

```rust
fn verify_tool_at_root(
    app: &AppState,
    tool: &ToolDefinition,
    root: &Path,
    timeout: Duration,
) -> Result<String, AppError>;

fn looks_like_portable_binary_crash(detail: &str) -> bool;

fn create_host_staging_dir(
    tool: &ToolDefinition,
    category: &str,
) -> Result<PathBuf, AppError>;

fn prepare_local_run_cache(
    app: &AppState,
    tool: &ToolDefinition,
    staging: Option<&Path>,
) -> Result<PathBuf, AppError>;

fn deploy_npm_as_portable_bundle(
    app: &AppState,
    tool: &ToolDefinition,
    staging: &Path,
    keep_warm: bool,
    package_name: &str,
    is_update: bool,
    combined: String,
) -> Result<ToolCommandResult, AppError>;

fn incremental_sync_with_backup(
    staging: &Path,
    destination: &Path,
    backup: &Path,
) -> Result<(), AppError>;
```

### 3. Contracts

- Staging must pass the resolved tool `--version` probe before deployment.
- PowerShell installers receive a host-local staging path via `--dir` with `TEMP`/`TMP` on the host SSD.
- Cross-volume updates for small/medium trees use `incremental_sync_with_backup` (diff-backup marker `.portable-diff-backup` + `.portable-added-files`) so unchanged files incur zero USB writes or deletes and rollback restores exact prior state.
- Cross-volume large npm trees (`> 80` files) write only `portable-bundle.tar.gz` + `portable-bundle.json` atomically to the portable drive and hydrate/verify `%LOCALAPPDATA%\Portable-AI-Dev-Kit\run-cache\<tool-id>` stamped with `bundle:<version>:<archive_size>`.
- Recognized removable-drive failures include Bun `sentinel mismatch`, `Bun has crashed`, Windows loader `not compatible with the version of Windows`, and Go `unexpected fault address` + `fatal error: fault` + `memHashAES`/`0xc0000005`.
- `state/local-run-tools.json` records local-run tools; `is_local_run_tool_def` also recognizes `portable-bundle.json` directly for plug-and-play portability on new hosts.
- Launch redirects `HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, and `XDG_*` to portable `state/`, while host cache execution keeps `TEMP` and `TMP` on the host SSD.

## Scenario 2: Launch Auto-Update Isolation & Explicit Update Reliability

- Generated launcher `.bat` scripts and verification probes always set `AGY_CLI_DISABLE_AUTO_UPDATE=1` and `PORTABLE_AI_DISABLE_AUTO_UPDATE=1` (probes during install/update allow `ensureBinaryReady` while still setting `PORTABLE_AI_DISABLE_BG_UPDATE=1`).
- `freebuff` / `codebuff` `launcher.js` is patched idempotently (`patch_freebuff_launcher_file`) to honor `PORTABLE_AI_DISABLE_AUTO_UPDATE`, `PORTABLE_AI_DISABLE_BG_UPDATE`, `NPM_CONFIG_REGISTRY`, `300000ms` timeouts, and `PORTABLE_AI_BIN_CACHE_DIR` (host SSD execution for the 126MB standalone binary).
- Unversioned npm specs (e.g. `freebuff`) normalize to `@latest` during `update` (`npm_update_spec`) so `0.0.x` packages upgrade across minor versions.
- `antigravity` updates try native `agy.exe update` on host SSD staging (with `AGY_CLI_DISABLE_AUTO_UPDATE` removed) before falling back to `install.ps1`.
- Release builds must use `npm run tauri:build` (enabling `custom-protocol` to embed `dist/`).

### 4. Tests Required

- Portable-media crash signature positives and negatives (`portable_binary_crash_signatures_are_detected`).
- Incremental diff-sync & diff-rollback (`incremental_sync_and_diff_rollback_restore_exact_tree`).
- Portable bundle pack & hydrate round-trip (`portable_bundle_pack_and_hydrate_round_trip`).
- `freebuff` `launcher.js` patch & idempotency (`freebuff_launcher_patch_guards_startup_and_adds_bin_cache`).
- `npm_update_spec` normalization & missing npm `bin` target `Partial` detection.
- Process tree cancellation & timeout rollback (`src-tauri/src/process_tests.rs`).
