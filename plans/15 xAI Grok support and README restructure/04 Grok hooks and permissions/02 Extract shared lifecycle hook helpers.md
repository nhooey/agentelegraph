---
state: implemented
needs:
  - harness-adapter-launch-and-credential-seams
touches:
  - src/hooks/mod.rs
  - src/hooks/lifecycle.rs
  - src/hooks/claude/mod.rs
  - src/hooks/claude/pre_register.rs
  - src/hooks/claude/post_register.rs
  - src/hooks/claude/secrets.rs
observed-commit: d50c901
---

# Extract shared lifecycle hook helpers

## Observed state

`src/hooks/claude/` embeds harness-agnostic loopback HTTP pre-registration (`pre_register_claude_session`), environment loading (`ClaudeHookEnv`), 6-tool `PreToolUse` parity/patching orchestration, and `PostToolUse` `session_secret` caching alongside Claude-specific JSONL `custom-title` parsing.

## Desired state

- `src/hooks/lifecycle.rs` provides reusable, harness-parameterized building blocks shared by Claude Code and future hook-capable harnesses (`Grok`):
  - `HookRuntimeEnv` (`launch_mode`, `launch_name`, `state_dir`, `broker_base_url`, `mux_metadata`) built via `HookRuntimeEnv::from_env(harness)`.
  - `pre_register_hook_session(harness, env, ...)` posting loopback `POST /sessions/register` and persisting `0o600` credentials via `state_store::save_credential_in_dir`.
  - `evaluate_standard_pre_tool_use(...)` orchestrating native-title parity checks and `compute_tool_input_patch` across all six compact MCP tools (`register`, `wait`, `send`, `revoke`, `ack`, `query`).
  - `evaluate_standard_post_register(...)` unwrapping `session_secret`, resolving `registered_session_id`, persisting credentials, and formatting optional programmatic cards and unread reminders.
- `src/hooks/claude/` delegates to `src/hooks/lifecycle.rs` and retains only Claude JSONL `custom-title` reading, Claude-specific `additionalContext` formatting, and backwards-compatible public re-exports.

### Check

- Every existing test in `src/hooks/claude/` and `src/cli/harness/hook/` passes unchanged with zero behavioral diff to Claude Code hook stdin/stdout contracts or `0o600` credential files.
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Create `src/hooks/lifecycle.rs` exposing `HookRuntimeEnv`, `pre_register_hook_session`, `evaluate_standard_pre_tool_use`, and `evaluate_standard_post_register`, backed directly by `src/hooks/state_store.rs` and `src/hooks/patch.rs`.
2. Re-wire `src/hooks/claude/{mod,pre_register,post_register,secrets}.rs` as thin wrappers over `src/hooks/lifecycle.rs` while preserving existing public function signatures and Claude JSONL `custom-title` logic.
3. Run the full hook test suite to prove exact behavior preservation before implementing `src/hooks/grok/`.
