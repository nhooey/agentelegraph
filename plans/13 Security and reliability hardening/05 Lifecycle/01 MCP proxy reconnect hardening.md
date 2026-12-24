---
state: implemented
needs:
  - http-middleware-and-cancel-auth
  - unified-credential-store-and-patcher
touches:
  - src/proxy/mod.rs
  - src/proxy/state.rs
  - src/proxy/transport.rs
  - src/cli/daemon/mcp_proxy.rs
  - tests/integration/mcp_proxy.rs
observed-commit: d0c971c
---

# MCP proxy reconnect bounds, startup config hoisting, and cached credential injection

## Observed state

`agentelegraph mcp-proxy` (`src/proxy/mod.rs`, `src/proxy/transport.rs`) never injects cached secrets on `attempt == 0` or on `send`/`revoke`/`ack`/`query` (breaking pre-registered Codex, Claude, and Antigravity sessions), loops infinitely at 100% CPU when `/healthz` returns `200` while tool calls fail, ignores errors from re-`register` in `ensure_reconnected`, skips probing persisted `Mcp-Session-Id`s, sets no `connect_timeout`/`tcp_keepalive`/SSE idle read timeout, fails to select on `sse_wake` inside `run_sse_relay` or abort on permanent 4xx errors, records unverified `ProxyState.identity` before broker authorization (so stdin EOF cancels the victim's waiters), runs unlocked arbitrary-order `scan_dir_for_session_secret` under `state.lock()`, reloads YAML config and env-only `agy` version on every tool call, skips programmatic `query`/`ack` cards when `echo_rendered` is omitted, and mishandles downstream client responses and duplicate `in_flight_cancels`.

## Desired state

- `ProxyRuntime` receives `DisplayFormat` and `detect_agy_version()` (with binary fallback) loaded once at startup in `src/cli/daemon/mcp_proxy.rs`, removes dead `maybe_enqueue_antigravity_display_card`, and renders Antigravity programmatic `query`/`ack` cards whenever `programmatic_render != Never` without requiring `"echo_rendered": false`.
- `mcp-proxy` resolves cached credentials outside `self.state.lock()` through `src/hooks/state_store.rs` ordered by `vendor` (deleting `scan_dir_for_session_secret`), injects cached `(session_id, session_secret)` on unbound `attempt == 0` calls across all six MCP tools guarded by exact `session_id` ownership, and commits `ProxyState.identity` only after a non-error broker response.
- Reconnection enforces a single outer deadline, bounded retry cap, and exponential backoff, probes a persisted `Mcp-Session-Id` before re-initializing, fails `ensure_reconnected` when re-`register` returns an error or `isError: true`, supports HTTP-pre-registered rebind, opens `GET /mcp` coherently, and stops `run_sse_relay` on permanent 4xx responses while selecting on `sse_wake`.
- `UpstreamTransport` configures `reqwest::ClientBuilder::{connect_timeout, tcp_keepalive, read_timeout}` (with SSE idle read timeout above the broker's 15 s keep-alive), forwards client JSON-RPC responses cleanly without empty `method: ""`, and prevents key collisions in `in_flight_cancels`.

### Check

- Integration tests in `tests/integration/mcp_proxy.rs` verify unbound `attempt == 0` pre-registered Codex/Claude/Antigravity calls across all six tools, abrupt broker TCP drop recovery, finite `wait` elapsed-time deduction across restart, HTTP-pre-registered restart rebind, failed `register` + stdin EOF not cancelling a victim, permanent 4xx loop termination, and Antigravity `query`/`ack` cards rendered from real broker JSON.
- `cargo test --test integration mcp_proxy` passes with zero flaky sleeps.

## Transition

1. Hoist `DisplayFormat` and `detect_agy_version()` into `src/cli/daemon/mcp_proxy.rs` and `ProxyRuntime`, delete `scan_dir_for_session_secret` and `maybe_enqueue_antigravity_display_card`, and switch credential lookup onto `src/hooks/state_store.rs` outside `self.state.lock()`.
2. Wire exact-`session_id`-guarded `attempt == 0` credential injection across all six MCP tools, defer committing `ProxyState.identity` until non-error responses, fix Antigravity `query`/`ack` card eligibility, and fix downstream response forwarding and `in_flight_cancels` keying.
3. Add outer deadline, retry cap, backoff, `Mcp-Session-Id` probing, re-`register` error propagation, `reqwest::ClientBuilder::{connect_timeout, tcp_keepalive, read_timeout}`, `sse_wake` selection, and 4xx termination in `src/proxy/mod.rs` and `src/proxy/transport.rs`.
4. Add end-to-end resilience, pre-registered 6-tool, and real-DTO display tests in `tests/integration/mcp_proxy.rs`.
