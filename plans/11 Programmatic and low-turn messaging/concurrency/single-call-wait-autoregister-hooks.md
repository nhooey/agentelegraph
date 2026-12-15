---
state: implemented
needs:
  - http-registration-and-client
  - race-free-parallel-register-and-wait
touches:
  - src/hooks/antigravity/pre_register.rs
  - src/hooks/antigravity/post_register.rs
  - src/hooks/claude/pre_register.rs
  - src/hooks/claude/post_register.rs
  - src/cli/hook/antigravity.rs
  - src/cli/hook/claude.rs
  - plugins/harnesses/antigravity/hooks.json
  - plugins/harnesses/claude/hooks/hooks.json
  - skills/agentelegraph/SKILL.md
observed-commit: dfa6202
---

# Single-call wait_for_message auto-register hooks and skill contract

## Observed state

`WaitForMessageParams` (`src/protocol/mcp.rs`) and `WaitAuthPlan::AutoRegister` (`src/broker/auth.rs`) already allow an unbound `wait_for_message` call with `session_id`, `vendor`, and `workspace` to auto-register and return `session_secret`, yet harness hooks and skill instructions do not support this path end to end:

- `src/hooks/antigravity/pre_register.rs` enforces conversation-title parity only on `register`, skipping title sync and parity checks on auto-registering `wait_for_message`, and injects only `session_secret` rather than missing `session_id`, `vendor`, `workspace`, and `mode`.
- `src/hooks/antigravity/post_register.rs` and `src/hooks/claude/post_register.rs` match only `is_register_tool_name`, ignoring `session_secret` returned on `WaitForMessageResponse` (and `plugins/harnesses/antigravity/hooks.json` `PostToolUse` matcher excludes `wait_for_message`).
- `src/hooks/claude/pre_register.rs` and `plugins/harnesses/claude/hooks/hooks.json` match only `register`, leaving unbound `wait_for_message` calls without cached `session_secret` injection.
- `skills/agentelegraph/SKILL.md` instructs Antigravity `listen` sessions to call `register` in the foreground and then park `wait_for_message` as a second step rather than using single-call `wait_for_message` when pre-registered or parallel `register` + `wait_for_message` in one turn.

## Desired state

- **Unified `PreToolUse` parity and argument injection on `wait_for_message`:**
  - `src/hooks/antigravity/pre_register.rs` enforces title parity (and sets an unset conversation title via `ConversationService` when available) whenever `wait_for_message` carries registration metadata (`vendor` or `workspace`) or targets a session with cached title state, and injects missing `session_id`, `vendor`, `workspace`, `mode`, and cached `session_secret` via Antigravity `"overwrite"` without clobbering explicit arguments.
  - `src/hooks/claude/pre_register.rs` and `plugins/harnesses/claude/hooks/hooks.json` match both `register` and `wait_for_message`, injecting cached `session_secret` (and missing `session_id`, `vendor`, `workspace`, `mode` when unbound) via `updatedInput`.
  - Pre-registered sessions (from [Antigravity hook pre-registration](../registration/antigravity-hook-pre-registration.md) or [Cross-harness pre-registration](../registration/cross-harness-pre-registration.md)) call `wait_for_message(timeout_seconds: -1)` directly as their sole Turn 1 MCP tool call and authenticate immediately through hook-injected `session_id` + `session_secret`.
- **Credential caching on `PostToolUse` for `wait_for_message`:**
  - `src/hooks/antigravity/post_register.rs` (plus `plugins/harnesses/antigravity/hooks.json`) and `src/hooks/claude/post_register.rs` extract and cache `session_secret` whenever a `wait_for_message` response carries a non-empty `session_secret`, keeping credential recovery intact even when `register` was bypassed via auto-registration.
- **One-turn skill contract:**
  - `skills/agentelegraph/SKILL.md` documents the clean decision tree for `listen` mode:
    - When `SessionStart` / `PreInvocation` confirms pre-registration, call `wait_for_message(timeout_seconds: -1)` directly (one tool call, one turn).
    - When hooks did not pre-register, issue `register` and `wait_for_message(timeout_seconds: -1)` in parallel inside a single turn (relying on `BindBarrier` for deterministic ordering).

## Transition

- Extend `BrokerPreToolInput::WaitForMessage` handling in `src/hooks/antigravity/pre_register.rs` and `src/hooks/claude/pre_register.rs` to perform parity checks and inject missing registration/auth fields via `"overwrite"` / `updatedInput`.
- Extend `src/hooks/antigravity/post_register.rs`, `src/hooks/claude/post_register.rs`, `plugins/harnesses/antigravity/hooks.json`, and `plugins/harnesses/claude/hooks/hooks.json` to match `wait_for_message` and persist any returned `session_secret`.
- Update `skills/agentelegraph/SKILL.md` with concise one-turn `listen` startup guidance (pre-registered single `wait_for_message` vs. un-hooked parallel `register` + `wait_for_message`).
- Add unit tests in `src/hooks/antigravity/pre_register.rs`, `src/hooks/antigravity/post_register.rs`, `src/hooks/claude/pre_register.rs`, and `src/hooks/claude/post_register.rs` covering auto-registering `wait_for_message` parity, field injection, and secret caching.
