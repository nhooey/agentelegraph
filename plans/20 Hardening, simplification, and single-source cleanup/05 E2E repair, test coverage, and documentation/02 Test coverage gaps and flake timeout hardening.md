---
state: approved
needs:
  - core-broker-display-and-tailnet-hardening
  - federation-security-and-nats-outbox-reliability
  - archive-locking-crash-safety-and-tiered-query-hot-path
  - daemon-lifecycle-mcp-sessions-and-eventlog-resilience
  - mcp-proxy-and-pty-launch-reliability
  - hooks-state-client-credentials-and-setup-hardening
  - packaging-dry-buildsrc-split-and-single-version-stamp
  - repair-e2e-drivers-and-clean-dead-test-fixtures
touches:
  - dev/checks/go.nix
  - dev/checks/shell.nix
  - tests/conformance/
  - cmd/agentelegraph/hook_bench_test.go
  - internal/server/daemon_test.go
  - internal/server/tailnet_daemon_test.go
  - internal/server/mcp_test.go
  - internal/natsfed/
  - internal/proxy/proxy_test.go
  - tests/nspawn/federation_chaos_lib/
observed-commit: d4dd0e8
---

# Test coverage gaps and flake timeout hardening

## Observed state

`dev/checks/go.nix` never runs Go tests under the 13 `tsOmitTags`, `dev/checks/shell.nix` skips `turn1-mcp-race`, and several real-world behaviors lack automated tests (`bindBarrier` concurrent `register`+`wait`, `DELETE /mcp` and `notifications/cancelled` cancelling parked `wait`/`send(wait_reply_seconds)`, post-restart Claude push restoration, real-broker `mcp-proxy` restart survival and `X-Agentelegraph-Internal-Rebind`, `grok-*` hooks in conformance/bench, `GET /federation/status`, and direct peer-to-peer + post-handoff remote revoke in `federation-nspawn`).
Meanwhile, tight `1s`–`5s` timeouts and `reserveFreePort` TOCTOU races cause intermittent flakes under load.

## Desired state

- `dev/checks/go.nix` runs Go tests with the production `tsOmitTags` tag list, and `dev/checks/shell.nix` includes `--check turn1-mcp-race` in `agy-workaround-canary`.
- Integration and conformance suites cover concurrent `bindBarrier` `register`+`wait`, `DELETE /mcp` and `notifications/cancelled` waiter cancellation, post-restart Claude push-channel restoration, real-broker `mcp-proxy` parked-`wait` restart survival and `X-Agentelegraph-Internal-Rebind`, `grok-*` hooks in `tests/conformance/` and `cmd/agentelegraph/hook_bench_test.go`, `GET /federation/status`, and direct peer-to-peer plus post-handoff remote revoke in `tests/nspawn/federation_chaos_lib/`.
- Test timeouts in `daemon_test.go`, `tailnet_daemon_test.go`, `mcp_test.go`, `internal/natsfed/`, and `tests/conformance/` are at least `10s`–`15s`, and test listeners bind OS-assigned `:0` ports directly without `reserveFreePort` TOCTOU races.

### Check

- `nix flake check` passes all Go (`-race`, `notsnet`, `tsOmitTags`), conformance, shellcheck, and canary checks across repeated `-count=3` local runs without flakes.
- `tests/nspawn/federation_chaos_lib/` passes `ruff` and `ty` lint/type checks (and the full `federation-nspawn` VM suite on Linux hosts).

## Transition

1. Wire `goBuild.tsOmitTags` (exported by [03 Packaging DRY buildSrc split and single version stamp](<../03 Config surface and Nix single-source collapse/03 Packaging DRY buildSrc split and single version stamp.md#desired-state>)) into `dev/checks/go.nix`, and add `--check turn1-mcp-race` to `dev/checks/shell.nix`.
2. Add missing `bindBarrier`, `DELETE /mcp` / `notifications/cancelled`, post-restart Claude push restoration, real-broker `mcp-proxy` restart + `X-Agentelegraph-Internal-Rebind`, `grok-*` conformance/bench, and `GET /federation/status` tests alongside direct peer-to-peer and post-handoff remote revoke scenarios in `tests/nspawn/federation_chaos_lib/`.
3. Replace `reserveFreePort` helpers with `:0` listener binding (reading `ln.Addr()` after bind) and widen `1s`–`5s` deadlines to `10s`–`15s`, verifying `-count=3` passes cleanly without flakes.
