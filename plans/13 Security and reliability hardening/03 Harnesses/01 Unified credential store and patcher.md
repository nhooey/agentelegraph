---
state: implemented
touches:
  - src/hooks/state_store.rs
  - src/hooks/patch.rs
  - src/hooks/mod.rs
  - src/hooks/claude/secrets.rs
  - src/hooks/antigravity/state_cache/conversation.rs
  - src/hooks/antigravity/state_cache/mod.rs
  - src/hooks/antigravity/state_cache/tests.rs
  - src/util/xdg.rs
observed-commit: d0c971c
---

# Unified locked credential store and shared 6-tool PreToolUse patcher

## Observed state

Claude (`secrets/`), Antigravity (`antigravity/`), Codex (`codex/`), and OpenCode (`opencode/`) maintain separate ad-hoc credential files with unlocked read-modify-write races (`src/hooks/antigravity/state_cache/conversation.rs`), missing `updated_at_ms`/`mode` fields (`src/hooks/claude/secrets.rs`), and unreadable `codex/` directories, while Claude and Antigravity duplicate separate 2-tool `PreToolUse` patchers (`compute_register_patch` and `compute_missing_fields_patch`) and `src/util/xdg.rs` permits filenames exceeding `NAME_MAX` (`255` bytes), lossy `a/b == a_b` collisions, and relative `XDG_*` base paths.

## Desired state

- `src/hooks/state_store.rs` provides a single schema-versioned local credential and session-state store serialized via Rust standard-library `std::fs::File::lock` / `lock_shared` / `unlock` and written via `crate::util::fs::{ensure_owner_only_dir, write_owner_only_atomic}` (`0o700`/`0o600`), covering `claude` (`secrets/`), `antigravity/`, `codex/`, and `opencode/` entries with `updated_at_ms`, `vendor`, `mode`, `session_id`, and `session_secret`, supporting vendor-prioritized lookup by `session_id` without losing concurrent updates.
- `src/hooks/patch.rs` provides one shared 6-tool `PreToolUse` patcher covering `register`, `wait`, `send`, `revoke`, `ack`, and `query` that injects cached identity and `session_secret` strictly when the tool call omits a target or matches the cached `session_id`, and merges safe mux metadata without leaking secrets across sessions.
- `src/util/xdg.rs` bounds `sanitize_filename_component` safely under `NAME_MAX` with a deterministic hash suffix to prevent lossy collisions, and `resolve_xdg_base_dir` ignores relative `XDG_*` paths per the XDG Base Directory Specification.
- Claude secret helpers (`src/hooks/claude/secrets.rs`) and Antigravity conversation cache helpers (`src/hooks/antigravity/state_cache/conversation.rs`) delegate persistence to `src/hooks/state_store.rs` with backward-compatible JSON deserialization of legacy state files.

### Check

- Unit tests in `src/hooks/state_store.rs` and `src/hooks/antigravity/state_cache/tests.rs` verify concurrent read-modify-write safety under `std::fs::File::lock`, `0o600` file permissions, backward-compatible reads, and vendor-prioritized `session_id` resolution across all four harness directories including `codex/`.
- Unit tests in `src/hooks/patch.rs` cover all six MCP tools (`register`, `wait`, `send`, `revoke`, `ack`, `query`), proving cached secrets are injected for matching or omitted targets and withheld whenever a caller explicitly names a different session.
- Unit tests in `src/util/xdg.rs` verify `256`-byte conversation IDs stay below `NAME_MAX`, `a/b` and `a_b` produce distinct filenames, and relative `XDG_STATE_HOME` / `XDG_CONFIG_HOME` values fall back to default home paths.

## Transition

1. Harden `sanitize_filename_component` and `resolve_xdg_base_dir` in `src/util/xdg.rs` while preserving lookup fallback for pre-existing unsuffixed filenames during read migration.
2. Implement `src/hooks/state_store.rs` using `std::fs::File::{lock, lock_shared, unlock}` and `crate::util::fs::{ensure_owner_only_dir, write_owner_only_atomic}` with schema-versioned records (`updated_at_ms`, `vendor`, `mode`, `session_id`, `session_secret`) and vendor-ordered `session_id` lookup across `antigravity/`, `secrets/`, `codex/`, and `opencode/`.
3. Delegate `src/hooks/claude/secrets.rs` and `src/hooks/antigravity/state_cache/conversation.rs` onto `src/hooks/state_store.rs`, keeping public signatures working until downstream harness leaves cut over.
4. Implement the shared 6-tool credential and metadata patcher in `src/hooks/patch.rs` and export both modules from `src/hooks/mod.rs`.
