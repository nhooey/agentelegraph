---
state: implemented
needs:
  - uniform-query-and-piggyback
touches:
  - src/bin/mux_e2e/mock_peer/protocol.rs
  - src/bin/mux_e2e/mock_peer/tests.rs
  - src/protocol/mcp.rs
  - src/protocol/snapshots/agentelegraph__protocol__mcp__tests__mcp_tool_catalog.snap
  - src/server/mcp.rs
  - tests/integration/e2e_broker/ack.rs
  - tests/integration/e2e_broker/delivery.rs
  - tests/integration/e2e_broker/display.rs
  - tests/integration/mux_e2e_driver/regressions.rs
  - tests/integration/mux_e2e_driver/tmux.rs
---

# Compact MCP catalog and uniform response envelope

## Observed state

`src/protocol/mcp.rs` and `src/server/mcp.rs` now advertise the consolidated six-tool compact MCP catalog (`register`, `query`, `send`, `revoke`, `wait`, `ack`) with flat Draft 2020-12 JSON Schemas (`4,464` serialized bytes total), quoted-metadata `toolSummary` templates, `QueryParams` / `CompactQuerySchema` conversion, participant-scoped `query` body privacy, and `CommandEnvelope<T>` JSON responses.
Temporary internal legacy tool-name dispatch aliases (`list_sessions`, `send_message`, `revoke_message`, `wait_for_message`, `ack_message`, unadvertised in `tools/list`) and `ListSessionsParams` / `ListSessionsResponse` remain in `src/server/mcp.rs` and `src/protocol/mcp.rs` so existing plugins, hooks, and E2E callers stay green until `plugins-hooks-docs-and-tests` migrates every caller and retires them cleanly.

## Desired state

- `tool_definitions` exposes the consolidated compact six-tool MCP surface (`register`, `query`, `send`, `revoke`, `wait`, `ack`), each embedding a quoted-metadata `toolSummary` template so tool-call rows display actual field values clearly quoted:

| Tool | Role and parameters | Quoted-metadata `toolSummary` template |
| --- | --- | --- |
| `register` | Bind or refresh a session (`RegisterParams`). | `Registering "<session_id>" (mode="<mode>", vendor="<vendor>")` |
| `query` | Uniform read tool accepting flat `CompactQuerySchema` (`view`: `sessions\|messages\|threads\|summary`, session/message globs and facets, `state`, `status`, time/age bounds `min_age_seconds` / `max_age_seconds` / `created_after_ms` / `created_before_ms`, `group_by`, `sort`, `limit`, `include_body`, `ttl_seconds`). | `Querying "<view>"` (with optional filter summary) |
| `send` | Peer send reusing `CompactSessionSelectorSchema` for `to_filter` plus `to_session`, `min_recipients`, `max_recipients`, `dry_run`, `body`, `thread_id`, `metadata`, `session_secret`, `wait_reply_seconds`, and reliability fields (`idempotency_key`, `require_ack`, `ack_timeout_seconds`). | `Sending to "<to_session>" (thread="<thread_id>")` |
| `revoke` | Revoke an unread message by `message_id`. | `Revoking message "<message_id>"` |
| `wait` | Drain or block for inbound messages (`0` drain, `>0` bounded wait, `-1` block). | `Listening as "<session_id>"` / `Checking inbox for "<session_id>"` |
| `ack` | Recipient acknowledgment and progress status (`message_id`, `status`, optional `note`). | `Acknowledging message "<message_id>" ("<status>")` |

- Every tool schema remains flat Draft 2020-12 JSON Schema with zero `$defs`, `$ref`, `oneOf`, `anyOf`, `default`, `format`, `minimum`, or `title` keys, and the total serialized catalog (including quoted-metadata `toolSummary` templates and `ack`) stays at or below `4,500` bytes so Antigravity CLI's 20k-token customization budget never evicts `agentelegraph` tools.
- Every MCP tool response serializes `CommandEnvelope<T>`, exposing `caller_awareness` only when non-empty and appending the compact awareness footer line to `rendered`.
- `BrokerMcpHandler::get_info` advertises `register, query, send, revoke, wait, ack` in its concise server instructions string.

## Transition

- Replace `ListSessionsParams` / `ListSessionsResponse` with `QueryParams` / `CompactQuerySchema` and rename `SendMessageParams`, `RevokeMessageParams`, `WaitForMessageParams`, and `AckMessageParams` tool registrations (`send`, `revoke`, `wait`, `ack`) in `src/protocol/mcp.rs` and `src/server/mcp.rs`.
- Embed the quoted-metadata `toolSummary` templates in all tool descriptions in `src/protocol/mcp.rs` while keeping total serialized catalog size at or below `4,500` bytes.
- Wrap all MCP tool JSON responses in `CommandEnvelope<T>` in `src/server/mcp.rs`.
- Update `tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs` and `serialized_tool_catalog_stays_within_compact_byte_caps` (`total <= 4_500`) in `src/protocol/mcp.rs`, plus unit tests asserting quoted-metadata `toolSummary` templates and wire deserialization across `query` views and filters.
