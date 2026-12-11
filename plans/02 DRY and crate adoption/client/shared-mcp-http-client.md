---
state: implemented
needs: []
touches:
  - src/client/mod.rs
  - src/client/mcp.rs
  - src/bin/mux_e2e/mock_peer.rs
  - tests/e2e_broker.rs
  - tests/mux_e2e_driver.rs
  - tests/upstream_workaround_canaries.rs
observed-commit: b784864
---

# Shared Streamable HTTP MCP client

## Observed state

Four separate files hand-roll Streamable HTTP MCP client plumbing (JSON-RPC 2.0 request IDs, `Accept: application/json, text/event-stream` headers, `Mcp-Session-Id` header propagation, `initialize` + `notifications/initialized` handshake, `tools/list`, `tools/call`, `notifications/cancelled`, `DELETE` session teardown, and SSE `data:` / JSON response parsing):

- `tests/e2e_broker.rs` defines a private `McpHttpClient` with `list_tools`, `call_tool_raw`, `call_tool`, `send_cancelled`, and SSE parsing.
- `src/bin/mux_e2e/mock_peer.rs` re-implements `initialize`, `tools/call`, and `parse_sse_data_lines`.
- `tests/mux_e2e_driver.rs` re-implements `parse_sse_or_json_rpc_result` and raw MCP POST calls.
- `tests/upstream_workaround_canaries.rs` re-implements `initialize_session`, `list_tools`, and `call_tool`.

Each copy subtly diverges on `.no_proxy()`, timeout configuration, and SSE parsing edge cases.

## Desired state

- `src/client/mcp.rs` (exported as `pub mod mcp;` from `src/client/mod.rs`) provides one reusable, fallible `McpHttpClient` (returning typed `McpClientError` with zero `unwrap`/`expect`/`panic` in library code):
  - Constructs its internal `reqwest::Client` with `.no_proxy()` and configurable timeout so loopback calls never stall behind proxy environment variables.
  - Exposes `initialize`, `list_tools`, `call_tool_raw`, `call_tool`, `send_cancelled`, `delete_session`, and `session_id()` accessors, plus public `parse_sse_data_lines` / `parse_sse_or_json_rpc_result` helpers for raw wire assertions.
- `src/bin/mux_e2e/mock_peer.rs`, `tests/e2e_broker.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs` migrate onto `agentelegraph::client::mcp::McpHttpClient`, deleting ~350–450 lines of duplicated HTTP/SSE/JSON-RPC boilerplate while preserving all test-specific raw-payload and error-path assertions.

## Transition

- Create `src/client/mcp.rs` with `McpHttpClient`, `McpClientError`, and pure SSE/JSON-RPC response parsing helpers, and export `pub mod mcp;` from `src/client/mod.rs`.
- Add focused unit tests in `src/client/mcp.rs` for SSE multi-event parsing, direct JSON responses, and error handling.
- Migrate `tests/e2e_broker.rs`, `src/bin/mux_e2e/mock_peer.rs`, `tests/mux_e2e_driver.rs`, and `tests/upstream_workaround_canaries.rs` to use `agentelegraph::client::mcp::McpHttpClient` (keeping thin test wrappers only where a test asserts panic-on-error ergonomics or sends intentionally malformed frames).
- Run `cargo test` across unit tests, `e2e_broker`, `mux_e2e_driver`, and `upstream_workaround_canaries` to verify full behavioral parity.
