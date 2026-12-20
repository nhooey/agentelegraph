---
state: implemented
needs:
  - session-metadata-schema-and-store
touches:
  - src/broker/register.rs
  - src/broker/wait.rs
  - src/broker/tests/activity.rs
  - src/broker/tests/auth.rs
  - src/broker/tests/clock.rs
  - src/broker/tests/history.rs
  - src/broker/tests/identities.rs
  - src/broker/tests/policy.rs
  - src/broker/tests/query.rs
  - src/broker/tests/register.rs
  - src/broker/tests/send.rs
  - src/broker/tests/wait.rs
  - src/cli/mod.rs
  - src/cli/broker/query.rs
  - src/cli/broker/send.rs
  - src/cli/daemon/push_bridge.rs
  - src/cli/harness/launch/mod.rs
  - src/client/mod.rs
  - src/core/display/ir.rs
  - src/core/display/mod.rs
  - src/core/display/table.rs
  - src/core/display/tests.rs
  - src/core/display/tool_card.rs
  - src/hooks/antigravity/prompt_submit.rs
  - src/hooks/antigravity/session_start.rs
  - src/hooks/antigravity/session_start/tests.rs
  - src/hooks/antigravity/stop.rs
  - src/hooks/claude/mod.rs
  - src/launch/pty/tests.rs
  - src/protocol/http.rs
  - src/protocol/mcp.rs
  - src/protocol/snapshots/agentelegraph__protocol__mcp__tests__mcp_tool_catalog.snap
  - src/server/mcp.rs
  - tests/integration/e2e_broker/idempotency.rs
  - tests/integration/e2e_broker/sessions.rs
  - tests/integration/launch_cli.rs
  - tests/integration/push_channels.rs
observed-commit: 4407cd4
---

# Register and session discovery API across MCP, HTTP, and CLI

## Observed state

`RegisterParams` in `src/protocol/mcp.rs` previously accepted only `session_id`, `vendor`, `workspace`, `description`, `supports_claude_channel`, `session_secret`, `mode`, and `include_recent_messages`, while `CompactSessionSelectorSchema` and `CompactQuerySchema` omitted `conversation_id`.
`BrokerService::register`, `POST /sessions/register`, `QueryParams::try_into_query`, `agentelegraph query`, and `agentelegraph send` did not pass through, filter, or display `conversation_id` or session `metadata`.

## Desired state

- **MCP `register`, `query`, and `send`:**
  - `RegisterParams` in `src/protocol/mcp.rs` accepts optional `conversation_id: Option<String>` and optional `metadata: BTreeMap<String, String>` (`#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]`), threading both through `BrokerService::register` into `RegisterInput`.
  - `CompactSessionSelectorSchema`, `CompactQuerySchema`, and `QueryParams` expose optional `conversation_id: Option<String>` so `query` (`view: sessions`) and `send` (`to_filter`) can look up or target peers by harness conversation ID.
  - `RegisterResponse` (`session` and `active_peers`) and `QueryResponse::Sessions` (`SessionQueryRow`) serialize `conversation_id` and `metadata` whenever present, omitting both keys when empty or unset so compact payloads stay lean.
  - All six advertised MCP tool schemas remain flat Draft 2020-12 (zero `$defs`, `$ref`, `oneOf`, or `anyOf`) and stay strictly within the serialized catalog byte cap (`<= 4,500 B`).
- **HTTP, broker, and client parity:**
  - `POST /sessions/register` accepts optional `conversation_id` and `metadata`, validates both with HTTP `400` on invalid input, preserves omitted values and merges metadata on secret-authenticated reconnects, and returns both on the stored session record.
  - `POST /query` (`view: sessions`) filters by `SessionSelector::conversation_id` and mirrors `conversation_id` and `metadata` on each returned peer JSON object while omitting unset or empty keys.
  - `BrokerService` and `BrokerClient` thread `conversation_id` and `metadata` without breaking callers that omit them.
- **CLI inspection:**
  - `agentelegraph query sessions --json` outputs `conversation_id` and `metadata` on every peer row when present and omits them when unset or empty.
  - `agentelegraph query` accepts `--conversation-id <glob>` (and `agentelegraph send` accepts `--filter-conversation-id <glob>`) to filter peers from scripts, status lines, and coordinators.
  - Default terminal tables (`QueryTableIr` and `SessionsTable`) stay compact without wrapping narrow terminals on long conversation IDs, while `--verbose` (`-v`) surfaces `CONVERSATION` (and `METADATA` when present) cleanly.

## Transition

- Add optional `conversation_id` and `metadata` to `RegisterParams` and optional `conversation_id` to `CompactSessionSelectorSchema`, `CompactQuerySchema`, and `QueryParams` in `src/protocol/mcp.rs`, keeping the six-tool catalog flat Draft 2020-12 and strictly `<= 4,500 B` and refreshing `src/protocol/snapshots/agentelegraph__protocol__mcp__tests__mcp_tool_catalog.snap`.
- Thread and validate `conversation_id` and `metadata` in `src/broker/register.rs`, verifying `POST /sessions/register`, `POST /query`, and `BrokerClient` round-trip parity.
- Wire `--conversation-id`, `--verbose`, `--filter-conversation-id`, and verbose table IR projections in `src/cli/mod.rs`, `src/cli/broker/query.rs`, `src/cli/broker/send.rs`, and `src/core/display/`.
- Add MCP, HTTP, CLI, and structured table IR tests covering `register` with and without `conversation_id` / `metadata`, invalid-input rejection, reconnect preservation and metadata merge, `query` and `send` `to_filter` matching by `conversation_id`, and catalog byte-cap enforcement.
