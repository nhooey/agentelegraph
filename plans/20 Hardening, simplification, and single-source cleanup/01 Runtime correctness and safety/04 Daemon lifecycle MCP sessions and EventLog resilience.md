---
state: implemented
touches:
  - internal/server/daemon.go
  - internal/server/mcp_sessions.go
  - internal/server/daemon_test.go
  - internal/server/mcp_test.go
  - internal/eventlog/dispatcher.go
  - internal/eventlog/nats_sink.go
  - internal/eventlog/file_sink.go
  - internal/eventlog/eventlog_test.go
observed-commit: d4dd0e8
---

# Daemon lifecycle MCP sessions and EventLog resilience

## Observed state

`internal/server/daemon.go` never schedules `BrokerService.PruneExpired`, allows `fedEngine` goroutines to outlive `svc.Shutdown`, and skips `BeginShutdown` and `router.Close` on the `serveErrCh` exit path.
`McpSessionManager` leaks disconnected `ServerSession` entries forever, lets concurrent `DELETE /mcp` and `lookupOrRestore` resurrect deleted sessions, leaks grace timers on post-`CloseAll` `GET /mcp`, and leaves `kw.Header()` unsynchronized against SEP-2575 `overrideStatus`; in `internal/eventlog/`, `FanoutDispatcher.Close` deadlocks on `NATSSink.mu` if `js.Publish` stalls, and `FileSink.rotateLocked` bricks permanently if reopening fails post-rename.

## Desired state

- `RunDaemonWithOptions` runs a supervised periodic `PruneExpired` background task, tears down `fedEngine` before `svc.Shutdown` and `bbolt` close, and executes `BeginShutdown` plus `router.Close` identically on both `ctx.Done()` and `serveErrCh` error paths.
- `McpSessionManager` evicts idle disconnected `ServerSession` entries, serializes `DELETE /mcp` against `lookupOrRestore` to prevent resurrection, rejects post-`CloseAll` requests without arming timers, and synchronizes `kw.Header()` mutations with `overrideStatus`.
- `FanoutDispatcher.Close` cancels or times out stalled `NATSSink` publishes without deadlocking on `NATSSink.mu`, and `FileSink.rotateLocked` recovers cleanly on subsequent writes if a post-rename reopen fails.

### Check

- `go test -race ./internal/server/... ./internal/eventlog/...` passes tests for periodic expired-session pruning, concurrent `DELETE /mcp` vs restore, post-`CloseAll` `GET /mcp` timer hygiene, `serveErrCh` graceful drain, `fedEngine` shutdown ordering, stalled `NATSSink` close completion within timeout, and `FileSink` post-rename recovery.

## Transition

1. Extract a shared graceful-drain helper in `internal/server/daemon.go` called on both `serveErrCh` and `ctx.Done()`, register `PruneExpired` as a supervised background task, and stop `fedEngine` before `svc.Shutdown` so NATS consumers never touch a closed `bbolt` handle.
2. Guard `McpSessionManager` mutations behind a unified closed/deleted lock so `DELETE /mcp` cannot lose to a concurrent `lookupOrRestore` and `GET /mcp` after `CloseAll` never arms grace timers, while serializing `kw.Header()` writes with SEP-2575 `overrideStatus`.
3. Pass a cancellable context into `NATSSink.Emit` rather than holding `NATSSink.mu` across blocking `js.Publish` calls, and reopen or lazily recreate the file handle in `FileSink` after any post-rename error so later events still persist.
