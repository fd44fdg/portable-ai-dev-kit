# Portable Runtime Contract

## Scenario: Verified Tool Fallback To Host Run Cache

### 1. Scope / Trigger

- Applies to NPM and PowerShell-script AI CLI tools installed in `src-tauri/src/portable.rs` when a command succeeds from host-local staging but fails after deployment to a removable drive.
- This prevents a known-good staging tree from being discarded when the removable medium corrupts or cannot load a standalone executable.
- If repeated reads of an unchanged removable-drive file produce different hashes, treat the medium as unreliable; never promote that portable copy as the trusted cache source.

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

fn promote_local_run_cache(
    app: &AppState,
    tool: &ToolDefinition,
    staging: Option<&Path>,
) -> Result<PathBuf, AppError>;
```

### 3. Contracts

- Staging must pass the resolved tool `--version` command before deployment.
- PowerShell installers must receive a host-local staging path through `--dir`; their `TEMP` and `TMP` must remain on the host while the installer runs.
- The removable-drive copy must pass a separate final probe before the install is committed normally.
- Recognized removable-drive failures include Bun `sentinel mismatch`, `Bun has crashed`, the Windows loader text `not compatible with the version of Windows`, and the Antigravity/Go combination `unexpected fault address` + `fatal error: fault` + `memHashAES`/`0xc0000005`.
- A generic `fatal error` without the complete Go crash combination is not a removable-media signature.
- A recognized final-probe failure may promote the already verified staging tree to `%LOCALAPPDATA%\Portable-AI-Dev-Kit\run-cache\<tool-id>`.
- `state/local-run-tools.json` stores the source package version; `.portable-run-stamp` in the cache must match it.
- Launch keeps portable `HOME`, `APPDATA`, and XDG paths, but host cache execution keeps `TEMP` and `TMP` on the host drive.

### 4. Validation & Error Matrix

| Condition | Required result |
|-----------|-----------------|
| Staging probe fails | Fail install; never register local-run mode |
| Final probe succeeds | Commit portable install; remove stale host cache registration |
| Final probe has recognized portable failure and cache probe succeeds | Commit in local-run mode and register cache version |
| Cache probe fails | Fail install and preserve diagnostic detail |
| Final probe has unrelated error | Roll back; do not classify it as portable-media failure |
| Same unchanged portable file yields different hashes | Reject it as a trusted source; use previously verified staging or obtain a fresh signed binary |

### 5. Good/Base/Bad Cases

- Good: PowerShell staging returns Antigravity 1.1.1, the F-drive copy emits the recognized Go fault, and the promoted host cache returns 1.1.1.
- Base: staging and F-drive copy both return the version; no host cache is needed and any stale registration is removed.
- Bad: npm returns `ETARGET`; this must not be mistaken for a portable-media failure.
- Bad: a copied F-drive executable still crashes on SSD and its Authenticode signature is `HashMismatch`; copying it again is not recovery.

### 6. Tests Required

- Unit test each recognized failure signature, a generic Go `fatal error` negative, and an npm/network negative.
- Assert PowerShell staging is created under the host temp root and outside the portable root.
- Assert a non-NPM staged tool can be promoted, stamped as `unknown`, registered, and resolved from the host cache.
- Installation transaction tests must assert rollback on an unrecognized final-probe failure.
- Runtime verification must assert cached `opencode --version` and `agy --version` exit 0 and launched processes remain alive beyond the immediate-start window.

### 7. Wrong vs Correct

#### Wrong

```rust
if detail.contains("sentinel mismatch") {
    promote_local_run_cache(app, tool, Some(&staging))?;
}
```

This misses Windows loader failures caused by the same removable-drive write corruption.

#### Correct

```rust
if looks_like_portable_binary_crash(&detail) {
    let cache = promote_local_run_cache(app, tool, Some(&staging))?;
    verify_tool_at_root(app, tool, &cache, POST_DEPLOY_VERIFY_TIMEOUT)?;
}
```

Promotion is allowed only because staging already passed its own executable probe.
