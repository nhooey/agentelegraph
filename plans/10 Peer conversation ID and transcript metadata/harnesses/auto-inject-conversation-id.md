---
state: proposed
needs:
  - register-and-discovery-api
touches:
  - src/hooks/antigravity/pre_register.rs
  - src/hooks/antigravity/state_cache.rs
  - src/hooks/claude/pre_register.rs
  - src/hooks/codex.rs
  - src/launch/
  - plugins/harnesses/opencode/agentelegraph.ts
  - skills/agentelegraph/SKILL.md
observed-commit: 43aa540
---

# Automatic harness conversation ID injection and skill wiring

## Observed state

Every supported harness already exposes a native conversation or session identifier to its hook or plugin layer, but none of them attach it to `register`:

- `src/hooks/antigravity/pre_register.rs` reads `conversationId` from the hook payload and `ANTIGRAVITY_CONVERSATION_ID` via `ConversationServiceEnv`, yet `inject_session_secret` patches only `session_secret` into `updatedInput`.
- `src/hooks/claude/pre_register.rs` parses `payload.session_id` (the Claude Code UUID) and `payload.transcript_path`, yet `compute_register_patch` populates only `session_id`, `vendor`, `workspace`, `mode`, and `session_secret`.
- `plugins/harnesses/opencode/agentelegraph.ts` receives `input.sessionID` in `tool.execute.before`, yet sets only `session_id`, `vendor`, `workspace`, `mode`, and `session_secret` on `output.args`.
- `src/hooks/codex.rs` inspects Codex rollout files for session titles, and `skills/agentelegraph/SKILL.md` does not document passing `conversation_id` when hooks are inactive.

## Desired state

Each harness automatically populates `conversation_id` (and optional local metadata when available) on `register` without requiring manual LLM entry, while never overwriting an explicitly supplied non-empty value:

| Harness | Source of `conversation_id` | Optional `metadata` keys | Injection mechanism |
| --- | --- | --- | --- |
| Antigravity CLI | `ANTIGRAVITY_CONVERSATION_ID` (fallback: hook payload `conversationId`) | `cmux_pane` / `tmux_pane` when launched or present in env | `PreToolUse` `updatedInput` in `src/hooks/antigravity/pre_register.rs` (handling both `Direct` and `CallMcpTool` shapes) |
| Claude Code | Hook payload `session_id` (Claude UUID) | `transcript_path` (from hook payload when non-empty) | `compute_register_patch` in `src/hooks/claude/pre_register.rs` |
| OpenCode | `input.sessionID` in `tool.execute.before` | — | `output.args` mutation in `plugins/harnesses/opencode/agentelegraph.ts` |
| Codex | `CODEX_THREAD_ID` / rollout session ID from `$CODEX_HOME/sessions/` when resolvable | `rollout_path` when resolved locally | `src/hooks/codex.rs` / `src/launch/` helper plus `SKILL.md` fallback |

- **Wrapper and launch parity:** when `agentelegraph launch` spawns a harness inside `cmux` or `tmux`, any local multiplexer pane identifier already known to the launcher can be surfaced through environment variables for optional session `metadata` without introducing external dependencies.
- **Graceful degradation:** when a harness runs without hooks (or when `ANTIGRAVITY_CONVERSATION_ID` is absent), `register` succeeds normally without `conversation_id`, and `skills/agentelegraph/SKILL.md` instructs Antigravity sessions to pass `conversation_id` from their session context only when hooks did not auto-inject it.
- **No secret leakage:** hooks never copy `session_secret`, CSRF tokens (`ANTIGRAVITY_CSRF_TOKEN`), or API credentials into session `metadata`.

## Transition

- Generalize `maybe_inject_cached_secret` / `inject_session_secret` in `src/hooks/antigravity/pre_register.rs` into a deterministic `updatedInput` patcher that injects missing `session_secret` and missing `conversation_id` (resolved from `ANTIGRAVITY_CONVERSATION_ID` / `ConversationServiceEnv` or payload `conversationId`) across both `ToolInputShape::Direct` and `ToolInputShape::CallMcpTool`.
- Extend `RegisterPatchContext` and `compute_register_patch` in `src/hooks/claude/pre_register.rs` to populate missing `conversation_id` from `payload.session_id` and optional `metadata.transcript_path` from `payload.transcript_path`.
- Update `tool.execute.before` in `plugins/harnesses/opencode/agentelegraph.ts` to populate missing `conversation_id` from `input.sessionID`.
- Add rollout conversation-ID extraction in `src/hooks/codex.rs` (and wire any available launch env propagation in `src/launch/`).
- Update `skills/agentelegraph/SKILL.md` to document automatic `conversation_id` sharing and fallback behavior, keeping the skill concise and free of private repo names or hardcoded user paths.
- Add unit tests in `src/hooks/antigravity/pre_register.rs`, `src/hooks/claude/pre_register.rs`, `src/hooks/codex.rs`, and the OpenCode plugin test suite verifying injection, explicit-value preservation, and graceful omission when absent.
