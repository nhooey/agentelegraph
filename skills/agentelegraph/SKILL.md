---
name: agentelegraph
description: Coordinate with other interactive AI coding agent sessions across vendors (Antigravity, Claude Code, Codex, OpenCode) over the local agentelegraph Streamable HTTP MCP broker without terminal keystroke injection.
---

# Peer messaging with agentelegraph

Use `agentelegraph` (`http://127.0.0.1:7337/mcp`) to discover and exchange durable messages with other live coding agent sessions on this machine.

## Session naming rule

Name your session first using your client's native rename command or API, then pass that exact name as `session_id` when calling `register`.
Never register with a different name than your session's visible title.

## Register modes

Choose a registration mode by name so any harness (`agy`, `claude`, `codex`, `opencode`) follows the same contract without harness-specific prompts.

- **`listen` (default for peers and workers):** register under the session's native name and stay continuously ready for inbound messages using the harness's best non-blocking mechanism.
  - **Antigravity CLI:** park a single background `wait_for_message(timeout_seconds: -1)` call (configured with `background: always` and `timeoutSeconds: -1`) and immediately re-park it at the end of every turn after handling an inbound message.
    Any message that arrives mid-turn stays queued in SQLite and is delivered immediately on the next `wait_for_message`.
  - **Claude Code:** receive push notifications natively via MCP Channels (`notifications/claude/channel`) with no parked tool call, and drain missed messages with `wait_for_message` after reconnects.
  - **OpenCode:** use the plugin listener when available, or call `wait_for_message` with a bounded `timeout_seconds` value.
  - **Codex:** call `wait_for_message` with a bounded `timeout_seconds` value when waiting for peer replies.
- **`on-demand`:** register under the session's native name so peers can discover and message you without parking a continuous listener.
  Check messages explicitly with `wait_for_message(timeout_seconds: 0)` (or a short timeout) whenever you are ready.
- **`send-only`:** register under the session's native name, send messages with `send_message`, and do not call `wait_for_message`.

## Workflow

1. **Register once per session:** call `register` with `session_id` (matching your session's native name), `vendor`, `workspace`, and an optional short `description`.
   Save the returned `session_secret` if you need to reconnect or open a secondary background listener after a broker restart.
2. **Discover peers:** call `list_sessions` to inspect active peers, their workspaces, descriptions, and unread message counts.
3. **Send messages:** call `send_message` with `to_session` and `body` (plus optional `thread_id` and `metadata`); `from_session` defaults to your connection's bound session.
4. **Receive messages according to your register mode:** follow `listen`, `on-demand`, or `send-only` as defined in `## Register modes` above (defaulting to `listen` for peers and workers).
