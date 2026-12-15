---
state: implemented
touches:
  - src/protocol/http.rs
  - src/server/http.rs
  - src/client/mod.rs
  - src/hooks/mod.rs
  - src/hooks/antigravity/pre_register.rs
observed-commit: dfa6202
---

# Loopback HTTP registration endpoint and Antigravity overwrite fix

## Observed state

`src/server/http.rs` mounts only `GET /healthz`, `GET /sessions`, `POST /waiters/cancel`, and the Streamable HTTP `/mcp` router, so hook processes and launch wrappers cannot register a session over plain loopback HTTP through `BrokerClient` (`src/client/mod.rs`).
In `src/hooks/mod.rs`, `HookDecision::to_antigravity_pre_tool_use_json` serializes `HookDecision::AllowWithUpdatedInput` under `"updatedInput"`, which Antigravity's strict protojson `PreToolUse` parser ignores instead of applying its documented shallow-merge `"overwrite"` key.
In `src/hooks/antigravity/pre_register.rs`, `maybe_inject_cached_secret` only injects `session_secret` and does not populate missing `session_id`, `vendor`, `workspace`, or `mode` fields.

## Desired state

- **Loopback HTTP registration:**
  - `src/server/http.rs` mounts `POST /sessions/register` backed directly by `BrokerService::register(params, None, None)`, accepting the typed `RegisterParams` JSON payload (inheriting optional `conversation_id` and `metadata` automatically once [Peer conversation ID and transcript metadata](../../10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md) lands) and returning `200 OK` with `RegisterResponse`, `400 Bad Request` on `DomainError`, `409 Conflict` / `403 Forbidden` on active-session or secret mismatch errors, or `503 Service Unavailable` on storage errors.
  - `src/protocol/http.rs` defines or re-exports typed request/response DTOs for `POST /sessions/register` (including `Deserialize` on `RegisterResponse` / HTTP DTO so `BrokerClient` parses `session`, `session_secret`, `created`, `mode`, `rendered`, `echo_inbound_rendered`, `unread_count`, `active_peers`, and `duration_ms`).
  - `BrokerClient` in `src/client/mod.rs` exposes `register_session(&RegisterParams)` with bounded loopback connect/request timeouts (`<= 500 ms` connect, `<= 2 s` total) and `.no_proxy()` so hooks degrade cleanly when the broker is down.
- **Antigravity `PreToolUse` `"overwrite"` contract:**
  - `HookDecision::to_antigravity_pre_tool_use_json` in `src/hooks/mod.rs` emits `{"decision": "allow", "overwrite": <object>}` matching Antigravity's documented `PreToolUse` protojson schema instead of `"updatedInput"`.
  - `src/hooks/antigravity/pre_register.rs` injects missing `session_id`, `vendor`, `workspace`, `mode`, and cached `session_secret` (preserving explicit non-empty values and handling both `Direct` and `CallMcpTool` argument shapes cleanly within Antigravity's top-level shallow-merge semantics) so a pre-registered session binds its `Mcp-Session-Id` seamlessly on its first MCP tool call.

## Transition

- Add `Serialize` / `Deserialize` HTTP DTO wiring for `POST /sessions/register` in `src/protocol/http.rs` (sharing domain types from `src/protocol/mcp.rs` and `src/core/`).
- Mount `.route("/sessions/register", post(register_session_handler))` in `src/server/http.rs` delegating to `BrokerService::register` and mapping `BrokerError` variants to explicit HTTP status codes.
- Add `BrokerClient::register_session` with tight loopback timeouts in `src/client/mod.rs`.
- Replace `"updatedInput"` with `"overwrite"` in `HookDecision::to_antigravity_pre_tool_use_json` in `src/hooks/mod.rs`, and generalize `maybe_inject_cached_secret` in `src/hooks/antigravity/pre_register.rs` to inject missing registration and auth fields across `Direct` and `CallMcpTool` shapes.
- Add unit and HTTP integration tests verifying `POST /sessions/register` create, secret-authenticated refresh, unauthorized rejection, `BrokerClient::register_session` round-trip and timeout behavior, and Antigravity `"overwrite"` JSON output.
