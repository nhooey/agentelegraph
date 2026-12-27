---
state: implemented
needs:
  - display-and-awareness-escaping
  - in-memory-query-and-differential-oracle
  - nix-config-serve-and-setup-parity
touches:
  - src/cli/args.rs
  - src/cli/mod.rs
  - src/cli/broker/mod.rs
  - src/cli/broker/ack.rs
  - src/cli/broker/activity.rs
  - src/cli/broker/cancel_waiter.rs
  - src/cli/broker/messages.rs
  - src/cli/broker/query/mod.rs
  - src/cli/broker/revoke.rs
  - src/cli/broker/status.rs
  - src/cli/broker/wait.rs
  - src/client/mod.rs
  - src/client/mcp.rs
  - src/client/tests.rs
  - src/protocol/mcp/catalog.rs
  - src/protocol/mcp/query_params.rs
  - src/protocol/mcp/mod.rs
  - src/protocol/mcp/tests.rs
  - src/protocol/http.rs
  - src/protocol/snapshots/
  - src/core/model/session.rs
  - src/broker/query.rs
  - src/server/http.rs
  - src/server/mcp.rs
observed-commit: d0c971c
---

# Unified CLI response shell, BrokerClient envelopes, and MCP/HTTP query parity

## Observed state

Nine broker CLI subcommands duplicate response formatting and exit-code handling (~200+ lines), top-level `ServeOverrides` (`--port`, `--host`, `--config`) are silently discarded on subcommands while `--system-config` is missing on client/daemon subcommands, `messages --from` is silently dropped, `query --exclude-self` silently degrades without credentials, `activity` evicts oldest stuck requests above 1,000 messages and accepts `--limit 0`, `unread` defaults to `include_body: true` contradicting documentation, `BrokerClient` drops `caller_awareness` on five mutation endpoints while HTTP `/messages/wait` and `/messages/send` omit structured `body` for `codex` callers (dumping raw Markdown in CLI `wait`), `McpHttpClient` takes `.last()` SSE event instead of filtering `crate::util::sse::parse_sse_json_events` for `"result"`/`"error"`, MCP `query` hides 7 parameters and ignores `status` on `messages`/`threads`, HTTP vs. MCP `query` disagree on `401`/`403` and `validate_message_body_scope`, and `SessionIdentity` / wire DTOs derive raw `Debug` over `session_secret`.

## Desired state

- One shared `emit_broker_response` shell in `src/cli/broker/mod.rs` unifies JSON output, terminal card/table rendering, `caller_awareness` footers, API error formatting, and exit codes across all nine broker CLI subcommands.
- `BrokerClient` (`src/client/mod.rs`) returns `CommandEnvelope<T>` uniformly across `register_session`, `send_message`, `wait_for_message`, `revoke_message`, and `ack_message`, HTTP `/messages/send` and `/messages/wait` preserve structured `body` payloads so CLI `wait` and `send --wait-reply` render native terminal cards for `codex`, and `McpHttpClient::parse_mcp_response_body` (`src/client/mcp.rs`) selects the JSON-RPC `"result"`/`"error"` frame from `crate::util::sse::parse_sse_json_events` over trailing server notifications.
- `CompactQuerySchema` and `QueryParams` (`src/protocol/mcp/{catalog,query_params}.rs`) route `status` according to `view`/`group_by` and expose `recipient_status`, `sender_status`, `caller_session`, `exclude_sessions`, `last_seen_within_seconds`, `delivered_after_ms`, `delivered_before_ms`, `peer`, and `since_id` while keeping the flat Draft 2020-12 catalog `<= 4,900 B` (accounting for the irreducible `+394 B` from exposing the 9 `QueryParams` fields above the `4,438 B` baseline); `BrokerService::query` owns `validate_message_body_scope` uniformly across HTTP and MCP, and `query_error_status` honors `provided_secret` (`403` on wrong secret vs. `401` on missing secret).
- `src/cli/args.rs` and `src/cli/mod.rs` reject non-default top-level `ServeOverrides` on subcommands and accept `--system-config` on client/daemon subcommands, `messages --from` routes through uniform `POST /query`, `query --exclude-self` errors cleanly when credentials are unavailable, `activity` runs a dedicated `AgeDesc` waiting-state query and rejects `--limit 0`, `unread` defaults to metadata-only (`include_body: false`) with opt-in `--include-body`, and manual `Debug` impls redact `session_secret` on `SessionIdentity` and wire DTOs.

### Check

- `src/protocol/mcp/tests.rs` passes catalog snapshot and byte-budget (`<= 4,900 B`, zero `$defs`/`$ref`/`oneOf`/`anyOf`) assertions plus `QueryParams` view-aware `status` routing tests.
- Unit and client tests in `src/client/tests.rs`, `src/cli/tests.rs`, and broker query tests verify `CommandEnvelope<T>` preservation, `McpHttpClient` trailing-notification SSE parsing, HTTP/MCP `401`/`403` and body-scope parity, top-level flag rejection, `messages --from`, `query --exclude-self`, `activity` `AgeDesc`/`--limit 0`, `unread` default `--no-body`, and redacted `Debug` output containing zero secret bytes.

## Transition

1. Implement manual redacting `Debug` impls for `SessionIdentity` and secret-bearing wire DTOs (`src/core/model/session.rs`, `src/protocol/{http,mcp/mod}.rs`), unify `validate_message_body_scope` in `src/broker/query.rs`, fix `query_error_status(provided_secret)` in `src/server/http.rs`, and preserve structured `body` on HTTP `/messages/send` and `/messages/wait`.
2. Update `CompactQuerySchema` and `QueryParams` in `src/protocol/mcp/{catalog,query_params}.rs` within the `<= 4,900 B` budget, update `BrokerClient` (`src/client/mod.rs`) to return `CommandEnvelope<T>`, and fix `McpHttpClient` SSE frame selection (`src/client/mcp.rs`).
3. Extract `emit_broker_response` in `src/cli/broker/mod.rs` and refactor all nine broker subcommands onto it while fixing `ServeOverrides` validation, `--system-config` plumbing, `messages --from`, `query --exclude-self`, `activity` `AgeDesc`/`--limit 0`, and `unread` metadata-only default (`--include-body`).
4. Update snapshots and add unit tests covering every CLI, client, SSE, and protocol parity invariant.
