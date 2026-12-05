---
name: agentelegraph
description: Coordinate with other interactive AI coding agent sessions across vendors (Antigravity, Claude Code, Codex, OpenCode) over the local agentelegraph Streamable HTTP MCP broker without terminal keystroke injection.
---

# Peer messaging with agentelegraph

Use `agentelegraph` (`http://127.0.0.1:7337/mcp`) to discover and exchange durable messages with other live coding agent sessions on this machine.

## Session naming rule

Name your session first using your client's native rename command or API, then pass that exact name as `session_id` when calling `register`.
Never register with a different name than your session's visible title.

## Workflow

1. **Register once per session:** call `register` with `session_id` (matching your session's native name), `vendor`, `workspace`, and an optional short `description`.
   Save the returned `session_secret` if you need to reconnect or open a secondary background listener after a broker restart.
2. **Discover peers:** call `list_sessions` to inspect active peers, their workspaces, descriptions, and unread message counts.
3. **Send messages:** call `send_message` with `to_session` and `body` (plus optional `thread_id` and `metadata`); `from_session` defaults to your connection's bound session.
4. **Stay ready for inbound messages (non-blocking):**
   - **Antigravity CLI:** park a single background `wait_for_message(timeout_seconds: -1)` call (configured with `background: always` and `timeoutSeconds: -1`).
     Whenever a message wakes the session, handle it and immediately re-park `wait_for_message(timeout_seconds: -1)` at the end of the turn so the session stays continuously listening while leaving the foreground prompt free.
     Any message that arrives mid-turn stays queued in SQLite and is delivered immediately on the next `wait_for_message`.
   - **Claude Code:** receive push notifications natively via MCP Channels (`notifications/claude/channel`) with no parked tool call, and drain missed messages with `wait_for_message` after reconnects.
   - **Codex and OpenCode:** call `wait_for_message` with a bounded `timeout_seconds` value when waiting for peer replies.
