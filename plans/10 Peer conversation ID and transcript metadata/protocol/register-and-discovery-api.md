---
state: proposed
needs:
  - session-metadata-schema-and-store
touches:
  - src/protocol/mcp.rs
  - src/protocol/http.rs
  - src/broker/
  - src/server/mcp.rs
  - src/server/http.rs
  - src/client/
  - src/cli/
  - src/core/display/
observed-commit: 43aa540
---

# Register and session discovery API across MCP, HTTP, and CLI

## Observed state

`RegisterParams` in `src/protocol/mcp.rs` accepts `session_id`, `vendor`, `workspace`, `description`, `supports_claude_channel`, `session_secret`, and `mode`, while `CompactSessionFilterSchema` exposes `session_id`, `vendor`, `workspace`, `mode`, `status`, `exclude_self`, `exclude_sessions`, and `ttl_seconds`.
`POST /sessions/register`, `GET /sessions`, `BrokerService`, `BrokerClient`, and `agentelegraph sessions` do not accept, pass through, filter, or display `conversation_id` or session `metadata`.

## Desired state

- **MCP `register` and `list_sessions`:**
  - `RegisterParams` in `src/protocol/mcp.rs` accepts optional `conversation_id: Option<String>` and optional `metadata: BTreeMap<String, String>` (`#[serde(default)]`).
  - `CompactSessionFilterSchema` adds optional `conversation_id: Option<String>` so `list_sessions` (and `send_message` `to_filter`) can target or look up peers by harness conversation ID.
  - `RegisterResponse` (`session` and `active_peers`) and `ListSessionsResponse` (`sessions`) serialize `conversation_id` and `metadata` whenever present, omitting both keys when empty/unset so existing compact payloads stay lean.
  - All MCP tool schemas remain flat Draft 2020-12 (zero `$defs`, `$ref`, `oneOf`, or `anyOf`) and stay strictly within the serialized catalog byte cap (`<= 3,700 B` on the current five-tool catalog, `<= 4,500 B` once [Uniform query and outbound status](../../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) consolidates `list_sessions` into `query`).
- **HTTP, broker, and client parity:**
  - `POST /sessions/register` accepts optional `conversation_id` and `metadata` and returns them on the stored session record.
  - `GET /sessions` accepts an optional `conversation_id` query parameter (and mirrors `conversation_id` and `metadata` on each returned peer JSON object).
  - `BrokerService` threads `conversation_id` and `metadata` from MCP and HTTP handlers into `RegisterInput` and `SessionFilter` without breaking existing callers that omit them.
- **CLI inspection:**
  - `agentelegraph sessions --json` outputs `conversation_id` and `metadata` on every peer row when present.
  - `agentelegraph sessions` accepts `--conversation-id <glob>` to filter peers from scripts, status lines, and coordinators, while keeping the default terminal table compact (showing `conversation_id` in `--verbose` or `--json` rather than wrapping narrow terminal columns).

## Transition

- Add optional `conversation_id` and `metadata` to `RegisterParams` and optional `conversation_id` to `CompactSessionFilterSchema` in `src/protocol/mcp.rs`, verifying `tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs` and `serialized_tool_catalog_stays_within_compact_byte_caps`.
- Mirror `conversation_id` and `metadata` in `src/protocol/http.rs`, `src/server/mcp.rs`, `src/server/http.rs`, `src/broker/`, and `src/client/`.
- Wire `--conversation-id` filtering and JSON/verbose output in `src/cli/` and `src/core/display/`.
- Add MCP, HTTP, and CLI integration tests covering `register` with and without `conversation_id` / `metadata`, reconnect preservation, `list_sessions` filtering by `conversation_id`, and catalog byte-cap enforcement.
