---
state: implemented
needs: [sqlite-persistence, streamable-http-transport]
touches: [src/tools/, src/main.rs]
observed-commit: 8922160
---

# Core MCP tools

## Observed state

No MCP tool schemas or tool handlers exist in the repository.

## Desired state

- The MCP server exposes four tools with typed JSON schemas: `register`, `list_sessions`, `send_message`, and `wait_for_message`.
- `register` creates or refreshes a session record with caller-supplied or auto-generated session ID, client vendor label, workspace/repo label, and optional description, updating its heartbeat timestamp.
- `list_sessions` returns active and recently seen peer sessions with liveness timestamps and unread message counts, applying configured TTL rules.
- `send_message` persists a message from sender to target (with optional thread/correlation ID and structured metadata) and immediately triggers the target's in-process wakeup hub.
- `wait_for_message` checks SQLite for pending messages first, otherwise blocks on the wakeup hub until one or more messages arrive or the optional timeout expires (supporting indefinite wait when timeout is omitted or `-1` for Antigravity CLI background calls), then atomically marks returned messages delivered.
- All tool errors map typed domain and storage failures to structured MCP error responses with no panics on malformed input.

## Transition

- Define typed request/response structs and JSON schemas for all four tools in `src/tools/schema.rs`.
- Implement tool handlers in `src/tools/handlers.rs`, wiring pure core transitions, SQLite storage, and wakeup hub notifications.
- Wire CLI startup, config loading, SQLite initialization, and HTTP server launch in `src/main.rs`.
- Add handler tests using the in-memory storage fake and live loopback HTTP tests covering Antigravity long-poll and Codex/OpenCode bounded-timeout flows.
