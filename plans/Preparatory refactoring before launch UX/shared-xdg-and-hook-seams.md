---
state: implemented
needs: []
touches:
  - src/util/mod.rs
  - src/util/xdg.rs
  - src/config/mod.rs
  - src/hooks/claude.rs
  - src/hooks/timing.rs
  - src/hooks/antigravity.rs
observed-commit: 3f9764e
---

# Shared XDG helpers and pure hook decision seams

## Observed state

XDG directory resolution and trimmed non-empty environment lookups are duplicated across three modules: `default_user_config_dir` in `src/config/mod.rs:321-355`, XDG/env helpers in `src/hooks/claude.rs:59,76-92`, and cache-directory resolution in `src/hooks/timing.rs:43-63`.
In `src/hooks/antigravity.rs:140-149`, `ConversationServiceEnv::from_env` reads `ANTIGRAVITY_CONVERSATION_ID` solely from the process environment, leaving no clean entry point for `SessionStart` hooks that receive `conversationId` on hook stdin while reading `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` from the environment.
In `src/hooks/antigravity.rs:158-235`, `evaluate_payload` mixes title-sync decision logic directly with async HTTP calls to `ConversationService`.
In `src/hooks/claude.rs:199-303`, register tool-input patching mutates a JSON object in place alongside a `modified: bool` flag, coupling patch computation with response assembly.

## Desired state

- A shared `src/util/xdg.rs` module provides pure-`std` XDG directory resolution (`$XDG_CONFIG_HOME`, `$XDG_CACHE_HOME`, `$XDG_STATE_HOME` / `$HOME` fallbacks) and `read_non_empty_env` helpers, eliminating all three duplicated copies in `src/config/mod.rs`, `src/hooks/claude.rs`, and `src/hooks/timing.rs`.
- XDG resolution remains pure `std` rather than depending on `dirs`, preserving the `$XDG_*` and `~/.config` / `~/.cache` contract on macOS where `dirs` returns `~/Library/Application Support`.
- `ConversationServiceEnv::from_env_with_fallback_conversation_id(Option<&str>)` in `src/hooks/antigravity.rs` prefers the process environment when present and falls back to a caller-supplied conversation ID (such as hook stdin `conversationId`) while still reading `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` from the environment; `from_env()` delegates to it with `None`.
- Antigravity title synchronization extracts a pure decision function returning `enum TitleSyncAction { SetInitialTitle(String), ValidateParity }` so `evaluate_payload` only performs I/O and dispatches on the explicit decision.
- Claude Code register patching extracts a pure `compute_register_patch(&tool_input, &context) -> BTreeMap<&'static str, Value>` function, eliminating the imperative `modified: bool` flag and making patch derivation directly unit-testable.

## Transition

- Create `src/util/xdg.rs`, expose it from `src/util/mod.rs`, and implement pure-`std` XDG directory helpers plus `read_non_empty_env` with unit tests covering unset, empty, whitespace-only, and explicit environment values.
- Migrate `src/config/mod.rs:321-355`, `src/hooks/claude.rs:59,76-92`, and `src/hooks/timing.rs:43-63` to call the shared `src/util/xdg.rs` helpers without changing resolved paths.
- Add `ConversationServiceEnv::from_env_with_fallback_conversation_id(Option<&str>)` in `src/hooks/antigravity.rs`, route `from_env()` through it, and add unit tests covering env precedence and fallback IDs.
- Extract `enum TitleSyncAction { SetInitialTitle(String), ValidateParity }` and its pure selector function in `src/hooks/antigravity.rs:158-235` with unit tests for all combinations of `current_title` and `requested`.
- Extract `compute_register_patch(&tool_input, &context) -> BTreeMap<&'static str, Value>` in `src/hooks/claude.rs:199-303`, apply the returned map without a `modified: bool` tracker, and verify existing and new hook unit tests pass.
- Run `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check`.
