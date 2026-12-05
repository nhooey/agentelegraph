---
state: implemented
needs: [domain-state-machine, shipped-defaults-config]
touches: [src/server/]
observed-commit: 8922160
---

# Streamable HTTP transport

## Observed state

No HTTP server, MCP transport layer, or in-process wakeup hub exists in the repository.

## Desired state

- The broker serves Streamable HTTP MCP over loopback (`127.0.0.1`) using the official `rmcp` crate and `axum`, with graceful shutdown on `SIGINT` and `SIGTERM`.
- Unauthenticated local loopback requests are accepted directly, and each MCP connection tracks its associated broker session ID once registered.
- An in-process wakeup hub (`tokio::sync::Notify` / broadcast registry keyed by `SessionId`) wakes blocked listeners immediately on message arrival with zero polling.
- A `/healthz` endpoint reports broker liveness and SQLite readiness for `launchd` and integration test checks.
- If `rmcp` cannot emit custom `notifications/claude/channel` server notifications over Streamable HTTP SSE, the compromise is recorded as a proposed plan node before falling back to a thin `axum` JSON-RPC 2.0 + SSE transport.

## Transition

- Verify `rmcp` Streamable HTTP server and custom server-notification support against the target crate version.
- Implement the `axum` router, `rmcp` Streamable HTTP service mount, `/healthz` handler, and graceful shutdown in `src/server/http.rs`.
- Implement the per-session in-process wakeup hub in `src/server/hub.rs` with unit tests verifying immediate notification and cleanup on disconnect.
