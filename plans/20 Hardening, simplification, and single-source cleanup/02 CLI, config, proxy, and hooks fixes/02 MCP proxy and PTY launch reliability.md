---
state: implemented
needs:
  - logging-archive-cli-display-overrides-and-unified-mux
touches:
  - internal/proxy/transport.go
  - internal/proxy/reconnect.go
  - internal/proxy/proxy.go
  - internal/proxy/state.go
  - internal/proxy/proxy_test.go
  - internal/cli/mcp_proxy_cmd.go
  - internal/launch/pty_runner.go
  - internal/launch/launch.go
  - internal/launch/pty_test.go
  - internal/launch/launch_test.go
observed-commit: d4dd0e8
---

# MCP proxy and PTY launch reliability

## Observed state

`internal/proxy/` discards `UpstreamSSEReadTimeout`, fails to reset `rt.sseStarted` when `runSSERelay` exits (permanently killing Claude push channels), uses an over-strict SSE parser that drops POST-SSE notifications, freezes stdin `readLoop` during synchronous `handleDownstreamNotification`, deadlocks `stdoutCh` on broken stdout pipes, omits per-attempt deadline clamping in `WaitForHealthz`, and drops `conversation_id` and `metadata` on reconnect rebind.
In `internal/launch/`, `pty_runner.go` skips waiter cancellation on non-banner `agy` exits and leaks `AGENTELEGRAPH_LAUNCH_RESUME_TOKEN` into nested fresh launches.

## Desired state

- `internal/proxy/transport.go` enforces `UpstreamSSEReadTimeout` (`45s`) on SSE stream reads, parses WHATWG EventSource framing (CRLF, optional space after `:`, multiline `data:`, comment frames), forwards server notifications carried on POST-SSE responses, and reads `workarounds.IsUserMarkdownSafe` (alongside `workarounds.DetectAgyVersionFromEnv` in `internal/cli/mcp_proxy_cmd.go`) rather than importing `internal/hooks`.
- When `runSSERelay` exits in `internal/proxy/reconnect.go`, `rt.sseStarted` resets so subsequent reconnects re-establish `GET /mcp` SSE streams, and `WaitForHealthz` clamps each probe timeout to the remaining reconnect deadline.
- `internal/proxy/proxy.go` processes `handleDownstreamNotification` asynchronously via a bounded worker queue and cancels the proxy context immediately if writing to `stdout` fails with a broken pipe, while `internal/proxy/state.go` preserves `conversation_id` and `metadata` across reconnect rebinds.
- `internal/launch/pty_runner.go` cancels parked waiters when `agy` exits without printing the exit banner, and `internal/launch/launch.go` scrubs `AGENTELEGRAPH_LAUNCH_RESUME_TOKEN` before spawning non-resume child launches.

### Check

- `go test -race ./internal/proxy/... ./internal/launch/...` passes regression tests covering SSE read-timeout cancellation, relay restart after SSE drop, WHATWG CRLF/multiline and POST-SSE notifications, slow notification handler non-blocking stdin reads, broken-pipe stdout teardown, `WaitForHealthz` deadline clamping, rebind metadata preservation, non-banner PTY exit cancellation, and resume-token scrubbing.

## Transition

1. Replace the SSE reader in `internal/proxy/transport.go` with a WHATWG-compliant scanner bounded by `UpstreamSSEReadTimeout`, forward POST-SSE notifications onto the notification sink, and swap `hooks.IsUserMarkdownSafe`/`hooks.DetectAgyVersionFromEnv` in `transport.go` and `cli/mcp_proxy_cmd.go` onto `internal/workarounds`.
2. Clear `rt.sseStarted` via `defer` inside `runSSERelay` in `internal/proxy/reconnect.go`, clamp per-probe HTTP timeouts to `time.Until(deadline)` in `WaitForHealthz`, persist `conversation_id` and `metadata` in `internal/proxy/state.go`, and decouple downstream notifications onto a bounded worker while cancelling on `stdout` write errors in `internal/proxy/proxy.go`.
3. Trigger waiter cancellation in `internal/launch/pty_runner.go` on every non-banner `agy` process exit before returning, and filter `AGENTELEGRAPH_LAUNCH_RESUME_TOKEN` out of fresh launch environments in `internal/launch/launch.go`.
