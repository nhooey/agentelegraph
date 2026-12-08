---
state: implemented
needs:
  - end-to-end-name-sync
touches:
  - plugins/antigravity/hooks.json
  - src/cli/hook.rs
  - src/cli/mod.rs
  - src/hooks/antigravity.rs
  - src/bin/check_agy_workarounds.rs
observed-commit: 3f9764e
---

# Antigravity SessionStart hook for conversation titling

## Observed state

`plugins/antigravity/hooks.json` registers only `PreInvocation` (`agentelegraph hook antigravity-prompt-submit`) and `PreToolUse` (`agentelegraph hook antigravity-pre-register`), with no `SessionStart` handler.
Because `agy` v1.5.23 has no `--name` or `--title` CLI flag, every fresh Antigravity session launched via `agentelegraph launch agy` currently executes a Turn 1 `run_command` tool call (`agentelegraph session-title --ensure <name>` or `--set <name>`) with `BypassSandbox: true`, adding transcript noise and an extra model tool step to startup latency.
Isolated `tmux` experiments against bare `agy` v1.5.23 established three concrete facts:

1. `SessionStart` fires synchronously before Turn 1 (`SessionStart` at `t+0 ms`, `PreInvocation` at `t+403 ms`).
2. `SessionStart` receives stdin JSON containing `conversationId`, `rootConversationId`, `cwd`, `workspacePaths`, `hookEventName`, `lastUserInput`, `modelName`, `transcriptPath`, and `artifactDirectoryPath`, plus `ANTIGRAVITY_CONVERSATION_ID`, `AGENTELEGRAPH_LAUNCH_NAME`, and `AGENTELEGRAPH_LAUNCH_MODE` in the environment.
3. With outer `ANTIGRAVITY_*` variables scrubbed, `agy` v1.5.23 does **not** inject `ANTIGRAVITY_LS_ADDRESS` or `ANTIGRAVITY_CSRF_TOKEN` into `SessionStart`, `PreInvocation`, or `PreToolUse` hook subprocesses (only into `run_command` subprocesses); when those two variables are present, `POST /product.v1.ConversationService/UpdateConversation` from `SessionStart` returns HTTP 200 and `GetConversation` reflects the updated `annotations.title` before Turn 1.

## Desired state

- `plugins/antigravity/hooks.json` registers a flat `SessionStart` handler running `agentelegraph hook antigravity-session-start` with a 5-second timeout.
- `HookCommand::AntigravitySessionStart` in `src/cli/mod.rs` and `src/cli/hook.rs` delegates to `antigravity::handle_session_start` in `src/hooks/antigravity.rs`:
  - Reads `conversationId` from the `SessionStart` stdin JSON (falling back to `ANTIGRAVITY_CONVERSATION_ID`) and reads `AGENTELEGRAPH_LAUNCH_NAME` from the environment.
  - When `AGENTELEGRAPH_LAUNCH_NAME` is set, immediately triggers best-effort multiplexer tab-title sync (`sync_mux_title`) so the terminal tab reflects the session name before Turn 1.
  - When `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` are also present, calls `ConversationService/GetConversation` / `UpdateConversation` (setting `annotations.title` when unset or matching `--set` launch semantics) before Turn 1 and emits a `SessionStart` `injectSteps` `systemMessage` informing the model that the conversation title is already set to `<name>` so it can skip the `agentelegraph session-title` `run_command` call completely.
  - When `ANTIGRAVITY_LS_ADDRESS` or `ANTIGRAVITY_CSRF_TOKEN` is absent (as in bare `agy` v1.5.23), exits cleanly with `{}` (never failing or blocking startup) so `skills/agentelegraph/SKILL.md`'s existing `agentelegraph session-title` CLI fallback continues to work seamlessly.
- `src/bin/check_agy_workarounds.rs` adds a `hook-conversation-service-env` canary probe (using scrubbed `ANTIGRAVITY_*` env vars in an isolated `tmux` workspace) that reports `still-broken` while `agy` omits `ANTIGRAVITY_LS_ADDRESS`/`ANTIGRAVITY_CSRF_TOKEN` from `SessionStart` hooks and flips to `fixed` once upstream `agy` injects them, signaling when the `session-title` Turn 1 fallback can be retired from default guidance.

## Transition

- Add `HookCommand::AntigravitySessionStart` in `src/cli/mod.rs` and dispatch it in `src/cli/hook.rs`.
- Implement `AntigravitySessionStartPayload` and `handle_session_start` in `src/hooks/antigravity.rs`, reusing `ConversationServiceEnv::from_parts`, `get_conversation_title`, `update_conversation_title`, and the multiplexer title sync helper.
- Add the `SessionStart` entry to `plugins/antigravity/hooks.json`.
- Add the `hook-conversation-service-env` probe to `src/bin/check_agy_workarounds.rs` so upstream `agy` hook env injection is tracked mechanically alongside `exit-hang` and `turn1-mcp-race`.
- Add unit and mock-HTTP tests in `src/hooks/antigravity.rs` covering title update + `injectSteps` output when `ConversationServiceEnv` is present, clean `{}` fallback when `ANTIGRAVITY_LS_ADDRESS`/`ANTIGRAVITY_CSRF_TOKEN` are absent, and no-op when `AGENTELEGRAPH_LAUNCH_NAME` is unset (resumed sessions).
