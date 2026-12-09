---
state: proposed
needs: []
touches:
  - Cargo.toml
  - Cargo.lock
  - src/util/mod.rs
  - src/util/fs.rs
  - src/util/path.rs
  - src/hooks/antigravity/state_cache.rs
  - src/hooks/claude/secrets.rs
  - src/hooks/timing.rs
  - src/bin/mux_e2e/mux_cmux.rs
observed-commit: 61fc760
---

# Atomic filesystem and PATH lookup helpers

## Observed state

Four modules hand-roll temporary file creation and renaming instead of using `tempfile` (already in `Cargo.toml`):

- `src/hooks/antigravity/state_cache.rs` maintains `STATE_TMP_COUNTER: AtomicU64`, `restrict_dir_permissions` (`0o700`), and manual `OpenOptions::create_new(true).mode(0o600)` + `sync_all()` + `rename()` + cleanup in `write_owner_only_atomic` for both session state and per-surface conversation caches.
- `src/hooks/claude/secrets.rs` duplicates `restrict_dir_permissions` (`0o700`), duplicates `util::xdg::sanitize_filename_component` inline in `secret_cache_path`, and writes secret files non-atomically via `OpenOptions::truncate(true)` in `write_owner_only_file`.
- `src/hooks/timing.rs` maintains `FILE_COUNTER: AtomicU64` and performs manual `std::fs::write(&tmp_path, ...)` + `std::fs::rename(&tmp_path, &final_path)` without cleanup on error.
- `src/bin/mux_e2e/mux_cmux.rs` writes `cmux-state.json.tmp` and renames it to `cmux-state.json` in `write_state_file` with no temp-file uniqueness or cleanup on failure.

Separately, no shared `PATH` executable lookup helper exists in `src/util/`, causing `src/bin/mux_e2e/state.rs` and `src/bin/check_agy_workarounds/runtime.rs` to maintain independent `is_executable` and `PATH` scanning implementations.

## Desired state

- `Cargo.toml` declares `which` as a direct dependency.
- `src/util/fs.rs` (exported from `src/util/mod.rs`) provides pure-`tempfile` atomic file helpers:
  - `ensure_owner_only_dir(dir: &Path) -> Result<(), std::io::Error>` creates `dir` recursively and enforces `0o700` permissions on Unix.
  - `write_atomic(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error>` creates a sibling `tempfile::NamedTempFile::new_in(parent)`, writes `bytes`, syncs, and atomically replaces `path` via `.persist(path)` (mapping `PersistError` to `std::io::Error` and cleaning up automatically on drop).
  - `write_owner_only_atomic(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error>` writes via `NamedTempFile::new_in(parent)`, enforces `0o600` permissions on Unix before persisting, calls `sync_all()`, and atomically replaces `path` via `.persist(path)`.
- `src/util/path.rs` (exported from `src/util/mod.rs`) delegates `PATH` executable lookup to `which`:
  - `is_executable_file(path: &Path) -> bool` checks that a direct file path is a regular executable file (for explicit binary override checks).
  - `find_on_path(binary: &str) -> Option<PathBuf>` delegates to `which::which(binary).ok()`.
  - `find_on_path_in(binary: &str, path_var: Option<&OsStr>, cwd: &Path) -> Option<PathBuf>` delegates to `which::which_in(binary, path_var, cwd).ok()` for deterministic `PATH` injection in tests.
- `src/hooks/antigravity/state_cache.rs`, `src/hooks/claude/secrets.rs`, `src/hooks/timing.rs`, and `src/bin/mux_e2e/mux_cmux.rs` delegate to `crate::util::fs`, removing `STATE_TMP_COUNTER`, `FILE_COUNTER`, duplicate `restrict_dir_permissions`, and non-atomic `truncate(true)` secret writes.
- `src/hooks/claude/secrets.rs` calls `crate::util::xdg::sanitize_filename_component` in `secret_cache_path` instead of duplicating character sanitization.

## Transition

- Add `which` to `[dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Create `src/util/fs.rs` with `ensure_owner_only_dir`, `write_atomic`, and `write_owner_only_atomic` backed by `tempfile::NamedTempFile::new_in` and `.persist()`, plus unit tests verifying atomic replacement, `0o700`/`0o600` Unix permissions, and zero leftover temp files.
- Create `src/util/path.rs` wrapping `which::which` and `which::which_in` alongside `is_executable_file`, plus unit tests covering executable files, non-executable files, directories, and multi-entry `PATH` precedence via `find_on_path_in`.
- Export `pub mod fs;` and `pub mod path;` from `src/util/mod.rs`.
- Migrate `src/hooks/antigravity/state_cache.rs`, `src/hooks/claude/secrets.rs`, `src/hooks/timing.rs`, and `src/bin/mux_e2e/mux_cmux.rs` to `crate::util::fs`, and replace the inline sanitizer in `src/hooks/claude/secrets.rs` with `crate::util::xdg::sanitize_filename_component`.
- Run `cargo test` and verify existing state-cache, secret-cache, timing, and `cmux` driver tests pass with owner-only atomic writes.
