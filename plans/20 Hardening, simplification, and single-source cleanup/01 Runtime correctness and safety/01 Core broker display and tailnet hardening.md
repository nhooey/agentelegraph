---
state: implemented
touches:
  - internal/core/display/wrap.go
  - internal/core/display/display_test.go
  - internal/core/retention/policy.go
  - internal/core/retention/policy_test.go
  - internal/core/retention/retention_test.go
  - internal/core/session.go
  - internal/core/state_test.go
  - internal/core/harness/harness.go
  - internal/core/harness/harness_test.go
  - internal/broker/wake.go
  - internal/broker/wait.go
  - internal/broker/alerts.go
  - internal/broker/broker_test.go
  - internal/protocol/mcp_catalog.go
  - internal/protocol/protocol_test.go
  - internal/protocol/testdata/mcp_tool_catalog.json
  - internal/tailnet/bridge.go
  - internal/tailnet/tailnet_test.go
observed-commit: d4dd0e8
---

# Core broker display and tailnet hardening

## Observed state

`internal/core/display/wrap.go` enters an infinite loop on non-CSI `\x1b` sequences when color wrapping is enabled, `internal/broker/wake.go` has single-flight, follow-up timer, and env-scrub defects, and `internal/broker/wait.go` can overflow `int64` on large wait timeouts.
Additionally, `internal/protocol/mcp_catalog.go` omits `include_archive` from `query`, `core.ParseClientVendor` drifts from `harness.Parse` aliases, `internal/core/retention/policy.go` uses `glob.Compile` directly instead of `core.CompileGlob`, `internal/broker/alerts.go` emits inaccurate CloudEvents fields, and `internal/tailnet/bridge.go` duplicates its accept/splice loop with an `Accept` error spin and blocking `Close`.

## Desired state

- When `color == true` and input contains OSC 8 hyperlinks, charset escapes, or a trailing `\x1b`, `internal/core/display/wrap.go` advances past the escape cleanly and terminates in linear time.
- When `WakeRunner` dispatches a follow-up wake, `InFlight` remains `true` throughout single-flight execution, `TimerScheduled` clears before `maybeDispatchFollowup`, and `ProcessWakeExecutor` scrubs `CLAUDECODE`, `ANTIGRAVITY_*`, `GROK_SESSION_ID`, `TMUX*`, and `AGENTELEGRAPH_ADMIN_TOKEN`.
- `resolveWaitTimeout` clamps large durations against `int64` overflow, `internal/broker/alerts.go` emits accurate configured alert timeout and attempt fields in CloudEvents payloads, `core.ParseClientVendor` shares the canonical vendor alias mapping with `harness.Parse`, and `internal/core/retention/policy.go` compiles globs via `core.CompileGlob`.
- MCP `query` exposes optional boolean `include_archive` in `internal/protocol/mcp_catalog.go` and `internal/protocol/testdata/mcp_tool_catalog.json` while keeping the flat Draft 2020-12 catalog `<= 4,900 B`.
- `internal/tailnet/bridge.go` uses one shared accept-and-splice loop with bounded backoff on transient `Accept` errors and non-blocking `Close` teardown.

### Check

- `go test -race ./internal/core/... ./internal/broker/... ./internal/protocol/... ./internal/tailnet/...` passes unit tests covering OSC 8 and trailing `\x1b` wrapping, concurrent `WakeRunner` follow-ups and env scrubbing, max-`uint64` wait timeout clamping, `"claude_code"` vendor normalization, `/` retention globs, MCP `query` `include_archive` schema and byte budget, and `tailnet/bridge` error-accept and close termination.

## Transition

1. Keep `internal/core` free of `internal/core/harness` imports (since `harness` imports `core`): align canonical vendor aliases in `internal/core/session.go` and add `"claude_code"` plus matching aliases in `internal/core/harness/harness.go`, backed by a cross-table parity test in `harness_test.go`.
2. Advance past non-CSI `\x1b` sequences (OSC 8, charset escapes, trailing ESC) before calculating wrap slices in `internal/core/display/wrap.go`, and swap `glob.Compile` for `core.CompileGlob` in `internal/core/retention/policy.go`.
3. Clear `TimerScheduled` before invoking `maybeDispatchFollowup` and guard `InFlight` restoration when a follow-up starts inside `internal/broker/wake.go`; capture configured alert timeout and delivery attempt fields before emitting CloudEvents in `internal/broker/alerts.go`; clamp `resolveWaitTimeout` before converting to `time.Duration` in `internal/broker/wait.go`.
4. Add `include_archive` to `internal/protocol/mcp_catalog.go`, regenerate `internal/protocol/testdata/mcp_tool_catalog.json`, verify `<= 4,900 B`, and collapse the two accept/splice loops in `internal/tailnet/bridge.go` onto one helper with backoff on transient `Accept` errors and channel-signaled `Close`.
