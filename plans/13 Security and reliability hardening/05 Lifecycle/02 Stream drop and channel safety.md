---
state: implemented
needs:
  - spoofing-privacy-and-pagination
  - mcp-proxy-reconnect-hardening
touches:
  - src/server/http.rs
  - src/server/mcp.rs
  - src/channels/mod.rs
  - src/broker/hub.rs
  - src/broker/service.rs
  - src/broker/send.rs
  - src/storage/sqlite/mcp_sessions.rs
  - tests/integration/push_channels.rs
  - tests/integration/e2e_broker/lifecycle.rs
observed-commit: d0c971c
---

# Dropped MCP stream cleanup, DELETE ownership, push channels, and reply-waiter races

## Observed state

Because `build_session_manager()` sets `keep_alive = None` (`src/server/http.rs`), abrupt disconnects on `GET /mcp` leave immortal zombie Claude push subscribers (`rmcp`'s `CachedTx` ignores closed channels) while abrupt drops on `POST /mcp` `wait` leave orphaned `handle_wait` tasks draining and discarding messages permanently.
Additionally, `DELETE /mcp` invokes `delete_mcp_session` twice and kills a live session's waiter/channel even when sent from a stale connection, direct-HTTP Claude channels go silent after broker restart + `Mcp-Session-Id` restore, `PushChannelRegistry::push_message` evicts live replacement peers via TOCTOU and blocks broadcast/alert loops on stalled `LocalEventBridge` receivers, `wait_reply_seconds` exit drops late replies for push subscribers and omits `reply_waiters` from `has_active_waiter`, `/healthz` still returns `200 OK` during the 225 ms shutdown drain window, and detached `mcp_sessions` rows grow without bound.

## Desired state

- `/mcp` `axum::middleware::from_fn_with_state` body-drop tracking middleware keyed by `Mcp-Session-Id` counts live `GET /mcp` streams (unregistering the connection's `ClaudeMcpChannel` driver after a short reconnect grace window when count reaches `0`) and cancels in-flight `POST /mcp` `wait` tokens via `McpSessionCancellations` whenever the `POST` response body drops.
- `WakeupHub` (`src/broker/hub.rs`) and `PushChannelRegistry` (`src/channels/mod.rs`) track owner `mcp_session_id` / monotonic registration IDs so `DELETE /mcp` (invoked once, removing the duplicate middleware call) and failed push sends evict only the exact owning registration and mark `exited` only when no live `mcp_sessions` binding remains.
- `rmcp::ServerHandler::on_initialized` (checking `rmcp::transport::streamable_http_server::SessionRestoreMarker`) and `resolve_bound_session` (`src/server/mcp.rs`) re-register `PushDriver::ClaudeMcpChannel(peer)` when `session.supports_claude_channel` is `true`, restoring direct-HTTP Claude push channels across broker restarts.
- `LocalEventBridge` pushes use `tokio::sync::mpsc::Sender::try_send` or bounded `tokio::time::timeout` so stalled bridges cannot block broadcast or alert loops, `wait_reply_seconds` hands off unclaimed matching replies to `PushChannelRegistry` on non-`Received` exit, `WakeupHub::has_active_waiter` and `active_waiter_ids` include `reply_waiters`, `/healthz` returns `503 Service Unavailable` once `shutdown_token.is_cancelled()`, and detached `mcp_sessions` rows are pruned by TTL and count cap.

### Check

- Integration tests in `tests/integration/push_channels.rs` and `tests/integration/e2e_broker/lifecycle.rs` verify abrupt TCP drops on `GET /mcp` retire zombie subscribers after the grace window, abrupt drops on `POST /mcp` `wait` cancel before draining incoming messages, stale `DELETE /mcp` leaves a live owner untouched, direct-HTTP Claude SSE reconnects receive pushes after broker restart, concurrent `Peer` replacement during push error keeps the replacement peer alive, `wait_reply_seconds` timeout/cancel delivers late replies to push subscribers while counting active reply waiters, `/healthz` returns `503` during shutdown drain, and detached `mcp_sessions` rows prune cleanly.
- `cargo test --test integration push_channels` and `e2e_broker::lifecycle` pass cleanly.

## Transition

1. Add monotonic registration IDs and owner `mcp_session_id` tracking to `PushChannelRegistry` (`src/channels/mod.rs`) and `WakeupHub` (`src/broker/hub.rs`), include `reply_waiters` in `has_active_waiter`/`active_waiter_ids`, and switch `LocalEventBridge` delivery to `tokio::sync::mpsc::Sender::try_send` / bounded `tokio::time::timeout`.
2. Add `/mcp` response-body drop middleware in `src/server/http.rs` for `GET /mcp` grace-window cleanup and `POST /mcp` `wait` cancellation, remove the duplicate `cancel_waiters_on_mcp_delete` invocation, return `503` from `/healthz` when `shutdown_token.is_cancelled()`, and add detached `mcp_sessions` TTL/count pruning in `src/storage/sqlite/mcp_sessions.rs`.
3. Re-register `ClaudeMcpChannel` on `on_initialized` (`SessionRestoreMarker`) and `resolve_bound_session` in `src/server/mcp.rs`, restrict `BrokerService::delete_mcp_session` (`src/broker/service.rs`) to matching owners and last-remaining bindings, and add the late-reply push handoff on non-`Received` exit from `wait_reply_seconds` in `src/broker/send.rs`.
4. Add disconnect, restart-push, concurrent replacement, reply-waiter race, shutdown `/healthz`, and `mcp_sessions` pruning integration tests.
