---
state: proposed
needs:
  - uniform-query-and-piggyback
touches:
  - src/protocol/mcp.rs
  - src/server/mcp.rs
observed-commit: d98b8ae
---

# Compact five-tool MCP catalog and uniform response envelope

## Observed state

`src/protocol/mcp.rs` and `src/server/mcp.rs` register five MCP tools (`register`, `list_sessions`, `send_message`, `revoke_message`, `wait_for_message`) with a total serialized catalog cap of `3,700` bytes enforced by `serialized_tool_catalog_stays_within_compact_byte_caps`.
`list_sessions` exposes only `CompactSessionFilterSchema`, `send_message` duplicates `CompactSessionFilterSchema` as `to_filter`, and each tool returns a bespoke JSON payload without a shared `CommandEnvelope`.

## Desired state

- `tool_definitions` exposes exactly five compact, uniform MCP tools, each embedding a quoted-metadata `toolSummary` template so tool-call rows display actual field values clearly quoted:

| Tool | Role and parameters | Quoted-metadata `toolSummary` template |
| --- | --- | --- |
| `register` | Bind or refresh a session (`RegisterParams`). | `Registering "<session_id>" (mode="<mode>", vendor="<vendor>")` |
| `query` | Uniform read tool accepting flat `CompactQuerySchema` (`view`: `sessions\|messages\|threads\|summary`, session/message globs and facets, `state`, `status`, time/age bounds `min_age_seconds` / `max_age_seconds` / `created_after_ms` / `created_before_ms`, `group_by`, `sort`, `limit`, `include_body`, `ttl_seconds`). | `Querying "<view>"` (with optional filter summary) |
| `send` | Peer send reusing `CompactSessionSelectorSchema` for `to_filter` plus `to_session`, `min_recipients`, `max_recipients`, `dry_run`, `body`, `thread_id`, `metadata`, and `session_secret`. | `Sending to "<to_session>" (thread="<thread_id>")` |
| `revoke` | Revoke an unread message by `message_id`. | `Revoking message "<message_id>"` |
| `wait` | Drain or block for inbound messages (`0` drain, `>0` bounded wait, `-1` block). | `Listening as "<session_id>"` / `Checking inbox for "<session_id>"` |

- Every tool schema remains flat Draft 2020-12 JSON Schema with zero `$defs`, `$ref`, `oneOf`, `anyOf`, `default`, `format`, `minimum`, or `title` keys, and the total serialized five-tool catalog (including quoted-metadata `toolSummary` templates) stays at or below `4,500` bytes so Antigravity CLI's 20k-token customization budget never evicts `agentelegraph` tools.
- Every MCP tool response serializes `CommandEnvelope<T>`, exposing `caller_awareness` only when non-empty and appending the compact awareness footer line to `rendered`.
- `BrokerMcpHandler::get_info` advertises `register, query, send, revoke, wait` in its concise server instructions string.

## Transition

- Replace `ListSessionsParams` / `ListSessionsResponse` with `QueryParams` / `CompactQuerySchema` and rename `SendMessageParams`, `RevokeMessageParams`, and `WaitForMessageParams` tool registrations in `src/protocol/mcp.rs` and `src/server/mcp.rs`.
- Embed the quoted-metadata `toolSummary` templates in all five tool descriptions in `src/protocol/mcp.rs` while keeping total serialized catalog size at or below `4,500` bytes.
- Wrap all five MCP tool JSON responses in `CommandEnvelope<T>` in `src/server/mcp.rs`.
- Update `tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs` and `serialized_tool_catalog_stays_within_compact_byte_caps` (`total <= 4_500`) in `src/protocol/mcp.rs`, plus unit tests asserting quoted-metadata `toolSummary` templates and wire deserialization across `query` views and filters.
