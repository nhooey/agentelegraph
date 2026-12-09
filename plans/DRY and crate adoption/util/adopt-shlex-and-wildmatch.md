---
state: proposed
needs: []
touches:
  - Cargo.toml
  - Cargo.lock
  - src/util/mod.rs
  - src/core/filter.rs
observed-commit: 98a6b0c
---

# Adopt shlex and wildmatch

## Observed state

Two low-level string utilities are hand-rolled in core library modules:

- `src/util/mod.rs` implements a manual safe-byte allowlist and single-quote replacement in `shell_quote`, `format_shell_command`, and `format_shell_command_with_env`, even though `shlex` is already resolved in `Cargo.lock`.
- `src/core/filter.rs` implements a 30-line manual backtracking loop in `glob_match(pattern: &str, text: &str) -> bool` for `*` and `?` wildcard matching in `SessionFilter`.

## Desired state

- `Cargo.toml` promotes `shlex` from a transitive lockfile dependency to a direct dependency and adds `wildmatch` as a zero-dependency direct dependency.
- `src/util/mod.rs` delegates `shell_quote`, `format_shell_command`, and `format_shell_command_with_env` to `shlex::try_quote` and `shlex::try_join` (handling `NulError` safely without `unwrap`/`expect`/`panic`, e.g., falling back cleanly or escaping NUL bytes while preserving exact POSIX shell output for valid arguments).
- `src/core/filter.rs::glob_match` delegates directly to `wildmatch::WildMatch::new(pattern).matches(text)`, removing the hand-rolled character-index backtracking loop while preserving exact case-sensitive `*` and `?` semantics (including Unicode scalars and repeated-star stress cases).
- Module doc comments in `src/util/mod.rs` and `src/core/filter.rs` no longer claim those helpers are hand-rolled to avoid external crates.

## Transition

- Add `shlex` and `wildmatch` to `[dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Replace the manual quoting logic in `src/util/mod.rs` (`shell_quote`, `format_shell_command`, `format_shell_command_with_env`) with `shlex::try_quote` / `shlex::try_join` and update unit tests for any equivalent POSIX quoting representation changes.
- Replace the manual `glob_match` body in `src/core/filter.rs` with `wildmatch::WildMatch::new(pattern).matches(text)` and verify all existing `glob_match` and `SessionFilter` unit tests pass.
- Run `cargo test` and `cargo clippy --all-targets --all-features -- -D warnings` to confirm zero regressions.
