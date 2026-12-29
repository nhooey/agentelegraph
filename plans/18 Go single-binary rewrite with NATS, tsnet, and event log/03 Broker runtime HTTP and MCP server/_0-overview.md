---
state: implemented
needs:
  - broker-service-wakeups-push-channels-and-alert-sweeper
  - streamable-http-mcp-catalog-and-rest-endpoints
---

# Broker runtime HTTP and MCP server

Implement the stateful `BrokerService` coordinator (`WakeupHub`, `PushChannelRegistry`, argv-only `WakeRunner`, `AlertSweeper`, static identities, and event-log emission), the stdlib `net/http` REST API with fail-closed `Host`/`Origin` enforcement, and the official `modelcontextprotocol/go-sdk` Streamable HTTP MCP server exposing the exact compact 6-tool catalog.

## Desired state

- `internal/broker/` orchestrates local session registration, message send/wait/revoke/ack, `wait_reply_seconds`, multi-driver push notifications (`ClaudeMcpChannel`, reserved `AntigravityMcpChannel`, `LocalEventBridge`), argv-only `wake_command` execution with cooldown and timeout, background unread/ack-expiry alert sweeps, and `EventDispatcher` dispatch on every authoritative transition.
- `internal/server/` exposes all nine local REST endpoints (`/healthz`, `POST /query`, `POST /sessions/register`, `GET /messages/{id}`, `POST /messages/{id}/status`, `POST /messages/{send,wait,revoke}`, `POST /waiters/cancel`) with `512 KiB` body caps, fail-closed `Host`/`Origin` middleware, and constant-time admin-token checks.
- Streamable HTTP MCP mounted at `server.mcp_path` via `github.com/modelcontextprotocol/go-sdk` (`v1.9.1`) advertises the exact 6-tool flat Draft 2020-12 catalog matching `src/protocol/snapshots/agentelegraph__protocol__mcp__tests__mcp_tool_catalog.snap` (`<= 4,900 B`, zero `$defs`/`$ref`/`oneOf`/`anyOf`) and transparently restores persisted `Mcp-Session-Id` bindings across broker restarts.

### Check

- `go test -race ./internal/broker/... ./internal/server/...` verifies MCP tool catalog golden parity, byte-size caps, SSE keep-alive and drop grace windows, `Mcp-Session-Id` restart restoration, `ClaudeMcpChannel` notifications, `wake_command` cooldown/timeout, and all REST status codes and error envelopes.

## Scope boundaries

### Non-Goals

- Cross-node NATS federation transport and `tsnet` listeners (owned by `embedded-nats-federation-and-tsnet-goal`).
- CLI flags, harness hooks, `mcp-proxy`, and PTY `launch` (owned by `cli-hooks-proxy-and-pty-launch-goal`).

## Leaf split

- `01 Broker service wakeups push channels and alert sweeper.md`: `BrokerService`, `WakeupHub`, `PushChannelRegistry`, `WakeRunner`, `AlertSweeper`, `StaticIdentities`, and `Clock` injection.
- `02 Streamable HTTP MCP catalog and REST endpoints.md`: stdlib `net/http` security/REST router, `modelcontextprotocol/go-sdk` compact 6-tool catalog, and SQLite-backed `McpSessionManager` with upstream `#148` canary.
