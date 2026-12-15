---
state: implemented
needs:
  - http-registration-and-client
touches:
  - src/hooks/claude/mod.rs
  - src/hooks/claude/prompt_submit.rs
  - src/cli/hook/claude.rs
  - src/cli/hook/mod.rs
  - plugins/harnesses/opencode/agentelegraph.ts
  - src/launch/mod.rs
  - src/cli/launch/mod.rs
observed-commit: dfa6202
---

# Cross-harness programmatic pre-registration parity

## Observed state

Every non-Antigravity harness still spends at least one LLM turn on startup registration:

- **Claude Code:** `src/hooks/claude/mod.rs` (`claude-session-start`) and `src/hooks/claude/prompt_submit.rs` (`claude-prompt-submit`) run synchronously via `SyncHookAction` without contacting the broker, emitting only local `{ session_id, mode, vendor, workspace }` context and forcing a Turn 1 MCP `register` call even for `on-demand` and `send-only` sessions.
- **OpenCode:** `plugins/harnesses/opencode/agentelegraph.ts` waits for the LLM to invoke MCP `register` (`tool.execute.before` / `tool.execute.after`) before caching credentials or starting its background secondary MCP `wait_for_message` listener, even though the plugin already controls `client.session.get`, `client.session.update`, `client.tui.showToast`, and `startListener`.
- **Codex:** `plugins/harnesses/codex/` has no native `SessionStart` or `PreToolUse` hook surface, so `agentelegraph launch codex` always injects a Turn 1 `/agentelegraph register` prompt without pre-registering the session beforehand.

## Desired state

Each harness achieves the lowest turn count supported by its native lifecycle contract while sharing `POST /sessions/register` and owner-only credential caching:

| Harness | `on-demand` / `send-only` turns | `listen` turns | Pre-registration mechanism |
| --- | --- | --- | --- |
| Antigravity CLI | `0` | `1` (single `wait_for_message`) | `SessionStart` and async `PreInvocation` hooks (see [Antigravity hook pre-registration](antigravity-hook-pre-registration.md)) |
| Claude Code | `0` | `1` (MCP `register` to attach `ChannelRegistry` `Peer<RoleServer>`) | Async `SessionStart` and `UserPromptSubmit` hooks calling `POST /sessions/register` and caching `session_secret` |
| OpenCode | `0` | `0` | Plugin startup / `session.created` calling `POST /sessions/register`, syncing title, and launching `startListener` in `listen` mode |
| Codex | `0` (launch-managed) | `1` (bounded `wait_for_message` when polling) | `agentelegraph launch codex` calling `POST /sessions/register` pre-`exec` and caching credentials under XDG state |

- **Claude Code hooks:** `ClaudeSessionStart` and `ClaudePromptSubmit` run asynchronously in `src/cli/hook/mod.rs` and `src/cli/hook/claude.rs`, call `BrokerClient::register_session` using transcript `custom-title` / `AGENTELEGRAPH_LAUNCH_NAME`, `cwd`, `mode`, and cached `session_secret`, persist returned credentials into `secrets_dir` (`0o600`), sync the mux tab title, and emit compact `additionalContext` with confirmed `session_id`, `mode`, `unread_count`, and `active_peers` (never exposing `session_secret`).
  For `on-demand` and `send-only`, `src/launch/mod.rs` omits the Turn 1 `/agentelegraph register` prompt when hook pre-registration is active; for `listen`, Claude Code still executes one MCP `register` call (with cached secret auto-injected by `claude-pre-register`) so `ChannelRegistry` attaches the live `Peer<RoleServer>` for `notifications/claude/channel`.
- **OpenCode plugin:** `plugins/harnesses/opencode/agentelegraph.ts` pre-registers via `POST /sessions/register` on session creation/initialization when `AGENTELEGRAPH_LAUNCH_NAME` or a session title is resolved, synchronizes the OpenCode session title and multiplexer tab title, caches `{ session_id, session_secret, mode }` in memory, displays a concise TUI registration toast, and starts `startListener` immediately in `listen` mode so `src/launch/mod.rs` omits `--prompt "/agentelegraph register ..."` across all three modes.
- **Codex launch wrapper:** `src/cli/launch/mod.rs` pre-registers Codex sessions over `BrokerClient::register_session` before `exec`, stores credentials under `$XDG_STATE_HOME/agentelegraph/codex/` (`0o600`), and passes a minimal context hint (or omits the startup prompt for `on-demand` and `send-only` when pre-registration succeeds), degrading cleanly to the prompt flow when the broker is unreachable.

## Transition

- Convert `HookCommand::ClaudeSessionStart` and `HookCommand::ClaudePromptSubmit` to async handlers in `src/cli/hook/mod.rs` and `src/cli/hook/claude.rs`, wiring `BrokerClient::register_session`, credential caching, mux-title sync, and `active_peers` / `unread_count` `additionalContext` in `src/hooks/claude/mod.rs` and `src/hooks/claude/prompt_submit.rs`.
- Extend `plugins/harnesses/opencode/agentelegraph.ts` with startup / `session.created` HTTP pre-registration, credential caching, immediate `startListener` activation in `listen` mode, and `tool.execute.before` secret injection for subsequent `send_message` / `wait_for_message` calls.
- Add pre-`exec` HTTP registration and owner-only credential caching for Codex in `src/cli/launch/mod.rs`, and update `src/launch/mod.rs` to omit redundant startup register prompts per harness mode when pre-registration is enabled.
- Add Rust unit/integration tests for Claude async hooks and Codex launch pre-registration, plus TypeScript tests for OpenCode zero-turn startup and listener activation.
