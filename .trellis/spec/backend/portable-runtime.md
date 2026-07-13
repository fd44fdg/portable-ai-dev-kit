# Portable Runtime Contract

## Scenario: Verified NPM Tool Fallback To Host Run Cache

### 1. Scope / Trigger

- Applies to NPM AI CLI tools installed in `src-tauri/src/portable.rs` when a command succeeds from host-local staging but fails after deployment to a removable drive.
- This prevents a known-good staging tree from being discarded when the removable medium corrupts or cannot load a standalone executable.

### 2. Signatures

```rust
fn verify_tool_at_root(
    app: &AppState,
    tool: &ToolDefinition,
    root: &Path,
    timeout: Duration,
) -> Result<String, AppError>;

fn looks_like_bun_portable_crash(detail: &str) -> bool;

fn promote_local_run_cache(
    app: &AppState,
    tool: &ToolDefinition,
    staging: Option<&Path>,
) -> Result<PathBuf, AppError>;
```

### 3. Contracts

- Staging must pass the resolved tool `--version` command before deployment.
- The removable-drive copy must pass a separate final probe before the install is committed normally.
- Recognized removable-drive failures include Bun `sentinel mismatch`, `Bun has crashed`, and the Windows loader text `not compatible with the version of Windows`.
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

### 5. Good/Base/Bad Cases

- Good: staging returns a version, F-drive copy reports Windows loader incompatibility, promoted cache returns the same version.
- Base: staging and F-drive copy both return the version; no host cache is needed.
- Bad: npm returns `ETARGET`; this must not be mistaken for a portable-media failure.

### 6. Tests Required

- Unit test each recognized failure signature and a negative npm/network error.
- Installation transaction tests must assert rollback on an unrecognized final-probe failure.
- Runtime verification must assert cached `opencode --version` exits 0 and a launched process remains alive beyond the immediate-start window.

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
if looks_like_bun_portable_crash(&detail) {
    let cache = promote_local_run_cache(app, tool, Some(&staging))?;
    verify_tool_at_root(app, tool, &cache, POST_DEPLOY_VERIFY_TIMEOUT)?;
}
```

Promotion is allowed only because staging already passed its own executable probe.
