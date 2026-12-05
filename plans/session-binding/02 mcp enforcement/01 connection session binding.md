---
state: implemented
needs: [session-capability-token]
touches: [src/server/mcp.rs, src/tools/]
observed-commit: faee68a
---

# Connection session binding

## Observed state

`BrokerMcpHandler` holds no per-connection session state, so any connected MCP client can pass any arbitrary `from_session` to `send_message` or any `session_id` to `wait_for_message`.

## Desired state

- Each `BrokerMcpHandler` instance (one per Streamable HTTP `Mcp-Session-Id`) tracks its bound `SessionId` once `register` succeeds on that connection.
- `register` returns `session_secret` alongside `session` and `created`, and accepts an optional `session_secret` parameter so a reconnecting or secondary HTTP connection can prove ownership and re-bind to an existing `session_id`.
- `send_message` accepts an optional `from_session`: when omitted, it defaults to the connection's bound `SessionId`; when supplied, it rejects any value that does not match the bound `SessionId` with a structured MCP tool error.
- `wait_for_message` accepts an optional `session_id` (and optional `session_secret` for secondary connections): when bound, it rejects attempts to drain another session's inbox.
- Unbound connections calling `send_message` or `wait_for_message` without a valid `session_secret` receive a clear `CallToolResult::error` instructing them to call `register` first.

## Transition

- Add `bound_session: Arc<Mutex<Option<SessionId>>>` to `BrokerMcpHandler` in `src/server/mcp.rs` and bind it on successful `register`.
- Update `RegisterParams`, `RegisterResponse`, `SendMessageParams`, and `WaitForMessageParams` in `src/tools/schema.rs`.
- Enforce bound-session and `session_secret` checks in `BrokerService` (`src/tools/handlers.rs`) and `BrokerMcpHandler::call_tool`.
- Update `src/bin/live_agents_test.rs` prompts if needed so all four Nix CLIs continue to pass cleanly.
