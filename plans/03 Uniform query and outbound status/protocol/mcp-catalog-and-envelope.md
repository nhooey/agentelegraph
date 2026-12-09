---
state: proposed
needs:
  - uniform-query-and-piggyback
touches:
  - src/protocol/mcp.rs
  - src/server/mcp.rs
observed-commit: 61fc760
---

# Compact five-tool MCP catalog and uniform response envelope

## Observed state

`src/protocol/mcp.rs` and `src/server/mcp.rs` register five MCP tools (`register`, `list_sessions`, `send_message`, `revoke_message`, `wait_for_message`) with a total serialized catalog cap of `3,700` bytes enforced by `serialized_tool_catalog_stays_within_compact_byte_caps`.
`list_sessions` exposes only `CompactSessionFilterSchema`, `send_message` duplicates `CompactSessionFilterSchema` as `to_filter`, and each tool returns a bespoke JSON payload without a shared `CommandEnvelope`.

## Desired state

- **Breaking MCP consolidation:** `tool_definitions` exposes exactly five compact, uniform tools:
  - `register`: bind or refresh a session (`RegisterParams`).
  - `query` (replacing `list_sessions`): uniform read tool accepting a flat `CompactQuerySchema` (`view`: `sessions|messages|threads|summary`, session and message globs/facets, `state`, `status`, time/age bounds `min_age_seconds` / `max_age_seconds` / `created_after_ms` / `created_before_ms`, `group_by`, `sort`, `limit`, `include_body`, `ttl_seconds`).
  - `send` (replacing `send_message`): peer send reusing `CompactSessionSelectorSchema` for `to_filter` plus `to_session`, `min_recipients`, `max_recipients`, `dry_run`, `body`, `thread_id`, `metadata`, and `session_secret`.
  - `revoke` (replacing `revoke_message`): revoke an unread message by `message_id`.
  - `wait` (replacing `wait_for_message`): drain or block for inbound messages (`0` drain, `>0` bounded wait, `-1` block).
- Every tool schema remains flat Draft 2020-12 JSON Schema with zero `$defs`, `$ref`, `oneOf`, `anyOf`, `default`, `format`, `minimum`, or `title` keys, and the total serialized five-tool catalog stays at or below `4,500` bytes so Antigravity CLI's 20k-token customization budget never evicts `agentelegraph` tools.
- Every MCP tool response serializes `CommandEnvelope<T>`, exposing `caller_awareness` only when non-empty and appending the compact awareness footer line to `rendered`.
- `BrokerMcpHandler::get_info` updates its concise server instructions string to advertise `register, query, send, revoke, wait`.

## Transition

- Replace `ListSessionsParams` / `ListSessionsResponse` with `QueryParams` / `CompactQuerySchema` and rename `SendMessageParams`, `RevokeMessageParams`, and `WaitForMessageParams` tool registrations in `src/protocol/mcp.rs` and `src/server/mcp.rs`.
- Wrap all five MCP tool JSON responses in `CommandEnvelope<T>` in `src/server/mcp.rs`.
- Update `tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs` and `serialized_tool_catalog_stays_within_compact_byte_caps` (`total <= 4_500`) in `src/protocol/mcp.rs` plus wire deserialization tests covering `query` views and filters.
