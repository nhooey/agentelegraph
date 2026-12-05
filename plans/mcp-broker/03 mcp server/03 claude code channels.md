---
state: implemented
needs: [core-mcp-tools]
touches: [src/channels/, src/server/]
observed-commit: 8922160
---

# Claude Code channels

## Observed state

No MCP Channels notification dispatch or subscriber registry exists in the repository.

## Desired state

- Sessions registered with Claude Code channel capability maintain an active Streamable HTTP notification sink bound to their session ID.
- When `send_message` persists a message for a connected Claude Code peer, the broker emits a `notifications/claude/channel` MCP server notification carrying the sender, message ID, thread/correlation ID, and payload over that peer's Streamable HTTP stream.
- Messages pushed via channel notification remain durable in SQLite until acknowledged or drained, so a disconnected Claude Code session recovers missed messages on reconnect.
- Concurrent delivery works across mixed clients: a Claude Code peer receives push notifications while an Antigravity CLI peer wakes from a parked `wait_for_message` call without interference.

## Transition

- Add channel subscriber registration and disconnect cleanup to the server session registry in `src/channels/mod.rs`.
- Trigger `notifications/claude/channel` dispatch from `send_message` alongside `wait_for_message` wakeup.
- Add integration tests verifying concurrent delivery between a simulated Antigravity long-poll client and a simulated Claude Code SSE channel client, including reconnect recovery.
