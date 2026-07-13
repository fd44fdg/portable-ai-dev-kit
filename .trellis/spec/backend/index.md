# Backend Development Guidelines

## Guidelines Index

| Guide | Description | Status |
|-------|-------------|--------|
| [Portable Runtime](./portable-runtime.md) | Windows portable-tool deployment and host-cache contracts | Active |

## Pre-Development Checklist

- Read [Portable Runtime](./portable-runtime.md) before changing tool install, probe, rollback, cache, or launch behavior in `src-tauri/src/portable.rs`.

## Quality Check

- Run rustfmt, the complete Rust test suite, and Clippy with `-D warnings`.
- For portable runtime changes, verify both the host-local staging path and the final removable-drive path.
- Require a regression test for every newly observed process failure signature.
