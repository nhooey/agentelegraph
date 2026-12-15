---
state: implemented
touches:
  - src/server/mcp.rs
  - src/broker/wait.rs
  - src/broker/auth.rs
  - src/broker/tests/wait.rs
observed-commit: dfa6202
---

# Race-free parallel register and wait_for_message binding

## Observed state

In `src/server/mcp.rs`, each `BrokerMcpHandler::call_tool` reads `bound_session` independently without coordinating concurrent calls on the same Streamable HTTP `Mcp-Session-Id`.
When an agent collapses `register` and `wait_for_message` (or `send_message`) into parallel tool calls inside a single turn, `wait_for_message` frequently executes `WaitAuthPlan::plan(None, &params)` before `register` writes `bound_session`, failing with `DomainError::SessionNotBound` (when registration metadata is omitted) or colliding on `DomainError::SessionAlreadyActive` / `UnauthorizedSession` (when both calls carry registration metadata without a shared `session_secret`).
Inside `BrokerMcpHandler::call_tool` for `wait_for_message`, the `on_bind` callback sets the in-memory `bound_session` mutex but delegates `broker.bind_mcp_session(&mcp_id, &session_id)` to a detached `tokio::spawn`, creating a race window where SQLite `mcp_sessions.bound_session_id` is not yet persisted when a follow-up tool call or broker restart arrives.

## Desired state

- **Per-connection `BindBarrier`:**
  - `BrokerMcpHandler` maintains a lightweight per-`Mcp-Session-Id` registration barrier (built on `tokio::sync::watch` plus an RAII guard that always releases on completion or panic/cancel).
  - Entering `register` acquires the in-flight registration marker on that `BrokerMcpHandler` before calling `broker.register(...)`, updates `bound_session` and persists `bind_mcp_session` in SQLite before releasing the barrier, and notifies waiting sibling tool calls on completion.
  - Entering `wait_for_message`, `send_message`, or `revoke_message` while `bound_session` is `None` and an in-flight `register` is active on the same `BrokerMcpHandler` awaits the barrier (bounded to a short wait, for example `2 s`, and cancellable via `context.ct`) and re-reads `bound_session` before planning authentication.
- **Idempotent parallel registration metadata:**
  - Once `register` completes and binds `session_id` on the connection, a parallel `wait_for_message` that also carried matching `session_id`, `vendor`, and `workspace` observes `bound_session == Some(session_id)`, takes `WaitAuthPlan::Bound`, and parks immediately without triggering a duplicate-session error.
  - A parallel `wait_for_message` carrying a conflicting `session_id` still fails explicitly with `DomainError::UnauthorizedSession`.
- **Awaited SQLite session binding:**
  - `BrokerService::wait_for_message_with_on_bind` supports an async bind step (or returns immediately after authorization so `BrokerMcpHandler` awaits `persist_bound_session` before entering `WakeupHub`), eliminating the detached `tokio::spawn` in `src/server/mcp.rs` so `mcp_sessions.bound_session_id` is strictly durable before any listener parks.

## Transition

- Implement a small, self-contained `BindBarrier` with an RAII `RegisterFlightGuard` in `src/server/mcp.rs` and wire it into `BrokerMcpHandler::call_tool` for `register`, `wait_for_message`, `send_message`, and `revoke_message`.
- Replace the synchronous `on_bind` closure + detached `tokio::spawn` in `src/broker/wait.rs` and `src/server/mcp.rs` with an async binding hook (or two-phase authorize-then-wait split) so `persist_bound_session` is awaited before `WakeupHub::register_waiter`.
- Add deterministic concurrency tests in `src/broker/tests/wait.rs` and HTTP/MCP integration tests issuing concurrent `register` + `wait_for_message` (both bare `wait_for_message` and duplicate-metadata `wait_for_message`) and concurrent `register` + `send_message` on the same `Mcp-Session-Id`, asserting zero `SessionNotBound` / `SessionAlreadyActive` failures and durable SQLite `bound_session_id` before parking.
