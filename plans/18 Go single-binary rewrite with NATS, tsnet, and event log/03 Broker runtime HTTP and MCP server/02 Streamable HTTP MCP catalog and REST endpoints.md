---
state: implemented
needs:
  - broker-service-wakeups-push-channels-and-alert-sweeper
touches:
  - internal/protocol/
  - internal/server/
  - tools/check-go-sdk-session-store-canary.sh
  - dev/checks/shell.nix
observed-commit: a30e16b
---

# Streamable HTTP MCP catalog and REST endpoints

## Observed state

`src/protocol/mcp/catalog.rs`, `src/protocol/http.rs`, and `src/server/{http,mcp}.rs` implement the Axum REST API and `rmcp` Streamable HTTP MCP server (`4,832 B` catalog within a `<= 4,900 B` cap, matching `src/protocol/snapshots/agentelegraph__protocol__mcp__tests__mcp_tool_catalog.snap`, plus SQLite-persisted `Mcp-Session-Id` recovery).
Live verification confirmed `github.com/modelcontextprotocol/go-sdk` `v1.9.1`'s `StreamableHTTPHandler` holds sessions only in a private in-memory map (`modelcontextprotocol/go-sdk#148`).

## Desired state

- `internal/protocol/` defines JSON wire request/response envelopes for all nine local REST routes (`/healthz`, `POST /query`, `POST /sessions/register`, `GET /messages/{id}`, `POST /messages/{id}/status`, `POST /messages/{send,wait,revoke}`, `POST /waiters/cancel`) and constructs the six compact MCP tool definitions (`register`, `query`, `send`, `revoke`, `wait`, `ack`) with explicit flat Draft 2020-12 `InputSchema` objects containing zero `$defs`, `$ref`, `oneOf`, `anyOf`, `default`, `format`, `minimum`, `title`, or `additionalProperties: false`.
- `internal/server/` mounts all REST routes and `server.mcp_path` on Go stdlib `net/http.ServeMux` with `512 KiB` body limits (`http.MaxBytesReader`), strict `application/json` content-type validation, fail-closed `Host` and `Origin` middleware (supporting IPv6 brackets and `server.allowed_hosts`/`server.allowed_origins`), constant-time operator admin-token verification on `POST /waiters/cancel` (`all: true`), `15s` SSE keep-alives, `500ms` SSE drop grace windows for `ClaudeMcpChannel` cleanup, and a `RunDaemon(ctx, cfg)` bootstrap entrypoint extended by Domains `04` and `05` so CLI subcommands never import daemon subsystems directly.
- `internal/server/mcp_sessions.go` wraps `modelcontextprotocol/go-sdk` `v1.9.1`'s public `mcp.StreamableServerTransport` (`SessionID`) and `(*mcp.Server).Connect` with a thin SQLite-backed `McpSessionManager` over the `mcp_sessions` table (re-hydrating post-restart sessions by synthetically replaying persisted `initialize_params_json` through `initialize` + `notifications/initialized` before forwarding post-restart requests, preserving `session_epoch` ownership and zero idle eviction for parked `wait` listeners), paired with a 3-state retirement canary (`tools/check-go-sdk-session-store-canary.sh`, wired into `dev/checks/shell.nix`'s `shellcheckScripts`) tracking upstream `modelcontextprotocol/go-sdk#148`.

### Check

- Golden unit test compares serialized `tools/list` output from the Go `mcp.Server` directly against `src/protocol/snapshots/agentelegraph__protocol__mcp__tests__mcp_tool_catalog.snap` and asserts total serialized catalog size stays `<= 4,900 B` with per-tool caps matching `src/protocol/mcp/tests.rs`.
- `go test -race ./internal/protocol/... ./internal/server/...` verifies fail-closed `Host`/`Origin` rejections, `512 KiB` body limit enforcement, every REST status code, post-restart `Mcp-Session-Id` restoration via synthetic `initialize` + `notifications/initialized` replay without HTTP `404`, and `ClaudeMcpChannel` SSE push delivery.
- `nix flake check` passes `mux-e2e-shellcheck` including `tools/check-go-sdk-session-store-canary.sh`.

## Transition

1. Build `internal/protocol/` REST DTOs and explicit flat Draft 2020-12 MCP `Tool` definitions registered via low-level `(*mcp.Server).AddTool(tool, handler)` to prevent `jsonschema-go` from emitting `$defs` or `anyOf`.
2. Implement `internal/server/` stdlib `net/http` router, security middleware, REST handlers with byte-compatible error envelopes (`ApiErrorResponse`), and the `RunDaemon(ctx, cfg)` daemon bootstrap entrypoint.
3. Implement `internal/server/mcp_sessions.go` over `mcp.StreamableServerTransport` backed by `BrokerStore`'s `mcp_sessions` methods (synthetically replaying persisted `initialize_params_json` through `initialize` and `notifications/initialized` to complete the SDK handshake before forwarding post-restart client traffic), wire SSE grace-window cleanup, and add `tools/check-go-sdk-session-store-canary.sh` to `dev/checks/shell.nix`'s `shellcheckScripts`.
