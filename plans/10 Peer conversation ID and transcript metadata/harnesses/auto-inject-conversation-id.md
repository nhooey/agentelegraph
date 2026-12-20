---
state: implemented
needs:
  - register-and-discovery-api
touches:
  - plugins/opencode/agentelegraph.test.ts
  - plugins/opencode/agentelegraph.ts
  - src/broker/tests/alerts.rs
  - src/cli/harness/hook/antigravity.rs
  - src/cli/harness/launch/mod.rs
  - src/core/env.rs
  - src/hooks/antigravity/pre_register.rs
  - src/hooks/antigravity/pre_register/tests.rs
  - src/hooks/antigravity/prompt_submit.rs
  - src/hooks/antigravity/session_start.rs
  - src/hooks/antigravity/state_cache.rs
  - src/hooks/claude/mod.rs
  - src/hooks/claude/post_register.rs
  - src/hooks/claude/pre_register.rs
  - src/hooks/claude/prompt_submit.rs
  - src/hooks/codex.rs
  - src/hooks/metadata.rs
  - src/hooks/mod.rs
  - src/launch/mod.rs
  - src/launch/mux_metadata.rs
  - src/launch/tests.rs
observed-commit: ed48fbc
---

# Automatic harness conversation ID injection

## Observed state

Every supported harness exposes a native conversation or session identifier to its hook or plugin layer, yet previously none attached it to `register`:

- `src/hooks/antigravity/pre_register.rs` read `conversationId` from the hook payload and `ANTIGRAVITY_CONVERSATION_ID` via `ConversationServiceEnv`, yet `HookDecision::AllowWithUpdatedInput` (serialized by `src/hooks/mod.rs` as Antigravity's `"overwrite"` key) patched only `session_id`, `vendor`, `workspace`, `mode`, and `session_secret`.
- `src/hooks/claude/pre_register.rs` parsed `payload.session_id` (the Claude Code UUID) and `payload.transcript_path`, yet `compute_register_patch` populated only `session_id`, `vendor`, `workspace`, `mode`, and `session_secret`.
- `plugins/opencode/agentelegraph.ts` received `input.sessionID` in `tool.execute.before`, yet set only `session_id`, `vendor`, `workspace`, `mode`, and `session_secret` on `output.args`.
- `src/hooks/codex.rs` inspected Codex rollout files only for session titles and did not extract `CODEX_THREAD_ID` or local rollout identifiers.

## Desired state

Each harness automatically populates `conversation_id` (and optional safe local `metadata` when available) on `register` without requiring manual LLM entry, while never overwriting an explicitly supplied non-empty value:

| Harness | Source of `conversation_id` | Optional `metadata` keys | Injection mechanism |
| --- | --- | --- | --- |
| Antigravity CLI | `ANTIGRAVITY_CONVERSATION_ID` / `ConversationServiceEnv` (fallback: hook payload `conversationId`) | `cmux_pane`, `cmux_workspace`, `tmux_pane` when present in env | `PreToolUse` `"overwrite"` via `HookDecision::AllowWithUpdatedInput` in `src/hooks/antigravity/pre_register.rs` (handling both `Direct` and `CallMcpTool` shapes) and HTTP pre-registration in `session_start.rs` / `prompt_submit.rs` |
| Claude Code | Hook payload `session_id` (Claude UUID) | `transcript_path` (from hook payload when non-empty) and safe multiplexer pane keys (`cmux_pane`, `cmux_workspace`, `tmux_pane`) | `compute_register_patch` (`"updatedInput"`) in `src/hooks/claude/pre_register.rs` and HTTP pre-registration in `src/hooks/claude/mod.rs` |
| OpenCode | `input.sessionID` in `tool.execute.before` and `session.created` | — | `output.args` mutation and `POST /sessions/register` pre-registration in `plugins/opencode/agentelegraph.ts` |
| Codex | `CODEX_THREAD_ID` or rollout session ID from `$CODEX_HOME/sessions/` when resolvable | `rollout_path` and safe multiplexer pane keys when resolved locally | Pure rollout extraction in `src/hooks/codex.rs` wired into Codex pre-registration in `src/cli/harness/launch/mod.rs` |

- **Wrapper and launch parity:** `src/launch/mux_metadata.rs` and `LaunchSpec::propagate_mux_pane_env` propagate safe local multiplexer pane identifiers (`CMUX_SURFACE_ID`, `CMUX_WORKSPACE_ID`, `TMUX_PANE`) to launched harnesses without introducing external dependencies.
- **Graceful degradation:** when a harness runs without hooks or when `ANTIGRAVITY_CONVERSATION_ID` / `CODEX_THREAD_ID` / `input.sessionID` is absent or blank, `register` succeeds normally without `conversation_id`.
- **No secret leakage:** `src/hooks/metadata.rs` enforces secret-key filtering so hooks never copy `session_secret`, CSRF tokens (`ANTIGRAVITY_CSRF_TOKEN`), or API credentials into session `metadata`.
- **Documentation boundary:** `skills/agentelegraph/SKILL.md` guidance for fallback `conversation_id` sharing and privacy rules is owned by `transcript-and-statusline-correlation.md` so Plan `10` documentation lands in one place without overlapping parallel Plan `05` doc edits.

## Transition

- Add pure, secret-safe metadata merging (`src/hooks/metadata.rs`) and multiplexer pane env/metadata helpers (`src/launch/mux_metadata.rs`).
- Generalize the Antigravity `PreToolUse` patcher (`src/hooks/antigravity/pre_register.rs`) across `ToolInputShape::Direct` and `ToolInputShape::CallMcpTool` to inject missing `conversation_id` and safe multiplexer `metadata`, and thread both through HTTP pre-registration (`session_start.rs`, `prompt_submit.rs`, `state_cache.rs`).
- Extend `RegisterPatchContext`, `compute_register_patch`, and Claude HTTP pre-registration (`src/hooks/claude/`) to inject missing `conversation_id`, `metadata.transcript_path`, and safe multiplexer pane metadata.
- Update `plugins/opencode/agentelegraph.ts` and `plugins/opencode/agentelegraph.test.ts` to populate missing `conversation_id` from `input.sessionID` while preserving explicit non-empty values.
- Add pure Codex rollout/conversation-ID extraction in `src/hooks/codex.rs` and wire launch pane propagation plus Codex pre-registration metadata in `src/launch/` and `src/cli/harness/launch/mod.rs`.
- Add unit tests verifying automatic injection, explicit value preservation, graceful omission when absent or blank, and secret-safety invariants.
