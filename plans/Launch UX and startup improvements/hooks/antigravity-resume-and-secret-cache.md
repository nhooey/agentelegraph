---
state: implemented
needs:
  - antigravity-session-start
touches:
  - plugins/antigravity/hooks.json
  - src/cli/hook.rs
  - src/cli/mod.rs
  - src/cli/session_title.rs
  - src/hooks/antigravity.rs
  - src/hooks/mod.rs
  - src/util/xdg.rs
  - src/bin/check_agy_workarounds.rs
observed-commit: e9926d8
---

# Antigravity resume state and secret cache

## Observed state

Claude Code persists `session_secret` under `$XDG_STATE_HOME/agentelegraph/secrets/<session_id>.json` (`0o600` in a `0o700` directory) via `claude-post-register` and re-injects it automatically on `claude-pre-register` via `updatedInput`.
Antigravity has no on-disk per-conversation state or `session_secret` cache keyed by `conversationId`, and `plugins/antigravity/hooks.json` registers no `PostToolUse` handler.
After multiple compactions drop `session_secret` from the model context, running `agy --continue` while the prior broker registration is still within its live TTL causes `register(session_id: "<prev-name>")` without `session_secret` to be rejected as a live duplicate until TTL expiry.
In addition, because `agy` v1.5.23 strips `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` from `PreToolUse` hook subprocesses, `antigravity::evaluate_payload` currently falls back to `HookDecision::Allow` whenever `ConversationServiceEnv::from_env()` is `None`.
If a compacted or resumed Antigravity agent skips `agentelegraph session-title --ensure` and guesses a session name from stale context, `antigravity-pre-register` cannot block the drifted `session_id`.

## Desired state

- Each Antigravity conversation persists a local state file at `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (owner-only mode `0o600` inside a `0o700` directory, written atomically via temp-file and rename, with XDG state directory resolution from `src/util/xdg.rs`) storing `{ conversation_id, title, session_id, session_secret, updated_at_ms }`.
- Every update to the per-conversation state file performs a read-modify-write merge so updating `title` preserves cached `session_id` and `session_secret`, and updating registration credentials preserves cached `title`.
- `plugins/antigravity/hooks.json` registers a `PostToolUse` handler (`agentelegraph hook antigravity-post-register`) matching `agentelegraph` `register` and `call_mcp_tool` invocations.
- `HookCommand::AntigravityPostRegister` in `src/cli/mod.rs` and `src/cli/hook.rs` delegates to `antigravity::evaluate_post_register` in `src/hooks/antigravity.rs`, extracting `session.session_id` and `session_secret` from the `register` tool response and persisting them under `conversationId` (from hook stdin JSON, falling back to `ANTIGRAVITY_CONVERSATION_ID`).
- Whenever `agentelegraph session-title --ensure` or `--set` runs (in `run_command`, where `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` are injected) or `antigravity-session-start` resolves a title via `ConversationService`, the resolved `title` is persisted to the conversation's state file.
- In `antigravity-pre-register` (`PreToolUse`), title-parity enforcement resolves the expected title with live `ConversationService` taking precedence whenever `ConversationServiceEnv` is present, and falls back to the cached `title` for `conversationId` (from hook stdin JSON or `ANTIGRAVITY_CONVERSATION_ID`) when `ConversationServiceEnv` is absent:
  - When a live or cached title exists and `register` passes a mismatched `session_id`, `PreToolUse` denies the call via `validate_session_name_parity` and instructs the model to run `agentelegraph session-title --ensure` or `/rename`.
  - When neither `ConversationServiceEnv` nor a cached title exists yet (a brand-new conversation before `session-title` has run), `PreToolUse` allows cleanly without false-blocking first-time registration.
- In `antigravity-pre-register` (`PreToolUse`), when a `register` or `wait_for_message` call omits `session_secret` and a cached `session_secret` exists for `conversationId` with a matching `session_id`, the hook injects `session_secret` via `updatedInput` when supported by `agy`.
- `src/bin/check_agy_workarounds.rs` adds a `pre-tool-use-updated-input` canary probe verifying whether `agy` applies `PreToolUse` `updatedInput` mutations to MCP tool arguments.
- In `antigravity-session-start` (`SessionStart`), on resumed sessions where `AGENTELEGRAPH_LAUNCH_NAME` is unset and a cached state file exists for `conversationId`, the hook emits a concise `systemMessage` telling the model the cached conversation `title` and registered `session_id` state without exposing raw `session_secret` values in visible prose when `PreToolUse` `updatedInput` handles secret injection, and documents the safe fallback behavior while upstream `agy` does not yet apply `updatedInput`.

## Transition

- Add a reusable owner-only atomic JSON state helper in `src/hooks/antigravity.rs` (resolving `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` through `src/util/xdg.rs` with sanitized `conversation_id` filenames, `0o700` directory mode, `0o600` file mode, and temp-file rename).
- Update `src/cli/session_title.rs` and `antigravity::handle_session_start` so every resolved or updated conversation title (`--ensure`, `--set`, and `SessionStart` `ConversationService` lookup/update) merges `title` and `updated_at_ms` into the per-conversation state file.
- Extend `antigravity::handle_session_start` to read the cached state file when `AGENTELEGRAPH_LAUNCH_NAME` is unset (resumed `agy --continue` sessions) and emit a concise `injectSteps` `systemMessage` summarizing cached title and session state without leaking raw secrets into visible prose.
- Add `HookCommand::AntigravityPostRegister` in `src/cli/mod.rs`, dispatch it in `src/cli/hook.rs`, implement `antigravity::evaluate_post_register` to persist `session_id` and `session_secret` from `register` responses, and wire the `PostToolUse` handler in `plugins/antigravity/hooks.json`.
- Update `antigravity::evaluate_payload` (and `HookDecision::to_antigravity_pre_tool_use_json` in `src/hooks/mod.rs` as needed) to:
  - Extract `conversationId` from `PreToolUse` stdin JSON (falling back to `ANTIGRAVITY_CONVERSATION_ID`).
  - Fall back to cached `title` parity enforcement when `ConversationServiceEnv` is `None`, while still allowing brand-new conversations with no cached title yet and letting live `ConversationService` take precedence whenever env vars are injected.
  - Match both `register` and `wait_for_message` calls (including `call_mcp_tool` envelopes) and inject cached `session_secret` via `updatedInput` when `session_secret` is omitted and `session_id` matches the cached record.
- Add the `pre-tool-use-updated-input` canary probe to `src/bin/check_agy_workarounds.rs`.
- Add unit and mock-HTTP tests in `src/hooks/antigravity.rs` and `src/cli/session_title.rs` covering atomic `0o600` cache read/write merging, `session-title` cache updates, `PostToolUse` secret caching, `PreToolUse` cached-title parity denial and brand-new allow fallback, live `ConversationService` precedence over stale cache, `PreToolUse` `session_secret` injection for `register` and `wait_for_message`, and resumed `SessionStart` `systemMessage` output.
