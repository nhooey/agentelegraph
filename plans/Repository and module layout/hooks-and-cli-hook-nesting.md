---
state: implemented
needs: []
touches:
  - src/cli/hook/
  - src/hooks/antigravity/
  - src/hooks/claude/
observed-commit: a92ea30
---

# Nested hooks and CLI hook dispatchers

## Observed state

`src/cli/hook.rs` (277 lines) packs stdin reading and CLI dispatch for Claude Code, Antigravity, and Codex hooks into a single file.
`src/hooks/antigravity.rs` (914 lines) mixes broker HTTP client helpers, state caching, `SessionStart`, `PreRegister`, `PostRegister`, and `PromptSubmit` handlers into one file.
`src/hooks/claude.rs` (1,085 lines) mixes session-secret caching, `PreRegister`, `PostRegister`, `PostWait`, and `PromptSubmit` handlers into one file.

## Desired state

- `src/cli/hook.rs` is split into a nested directory module preserving all public re-exports in `src/cli/hook/mod.rs`:
  - `src/cli/hook/mod.rs`: top-level `run_hook` dispatch and re-exports.
  - `src/cli/hook/stdin.rs`: synchronous hook stdin reading and JSON payload decoding.
  - `src/cli/hook/claude.rs`: Claude Code hook subcommand entrypoints.
  - `src/cli/hook/antigravity.rs`: Antigravity hook subcommand entrypoints.
  - `src/cli/hook/codex.rs`: Codex hook subcommand entrypoints.
- `src/hooks/antigravity.rs` is split into a nested directory module preserving all public re-exports in `src/hooks/antigravity/mod.rs`:
  - `src/hooks/antigravity/mod.rs`: module wiring and `pub use` re-exports.
  - `src/hooks/antigravity/client.rs`: Antigravity broker/conversation helper calls.
  - `src/hooks/antigravity/state_cache.rs`: local conversation/secret state cache persistence.
  - `src/hooks/antigravity/session_start.rs`: `SessionStart` handler.
  - `src/hooks/antigravity/pre_register.rs`: `PreToolUse` register handler.
  - `src/hooks/antigravity/post_register.rs`: `PostToolUse` register handler.
  - `src/hooks/antigravity/prompt_submit.rs`: prompt-submit handler.
- `src/hooks/claude.rs` is split into a nested directory module preserving all public re-exports in `src/hooks/claude/mod.rs`:
  - `src/hooks/claude/mod.rs`: module wiring and `pub use` re-exports.
  - `src/hooks/claude/secrets.rs`: per-session secret lookup and persistence.
  - `src/hooks/claude/pre_register.rs`: `PreToolUse` register handler.
  - `src/hooks/claude/post_register.rs`: `PostToolUse` register handler.
  - `src/hooks/claude/post_wait.rs`: `PostToolUse` wait handler.
  - `src/hooks/claude/prompt_submit.rs`: prompt-submit handler.
- All existing external imports (`crate::hooks::antigravity::*`, `crate::hooks::claude::*`, `crate::cli::hook::*`) continue to compile without modification.

## Transition

- Convert `src/cli/hook.rs` into `src/cli/hook/{mod.rs, stdin.rs, claude.rs, antigravity.rs, codex.rs}` with zero behavioral changes and full `pub use` re-exports.
- Convert `src/hooks/antigravity.rs` into `src/hooks/antigravity/{mod.rs, client.rs, state_cache.rs, session_start.rs, pre_register.rs, post_register.rs, prompt_submit.rs}` keeping unit tests co-located with their owning submodule.
- Convert `src/hooks/claude.rs` into `src/hooks/claude/{mod.rs, secrets.rs, pre_register.rs, post_register.rs, post_wait.rs, prompt_submit.rs}` keeping unit tests co-located with their owning submodule.
- Verify `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check` pass cleanly.
