---
state: implemented
needs:
  - opt-in-embedded-tsnet-transport-and-tailscale-grants
  - zero-coupling-sinks-replay-and-redaction-verification
  - reconnect-mcp-proxy-pty-launch-and-push-bridge
touches:
  - tests/conformance/
  - dev/checks/go.nix
  - dev/checks/default.nix
observed-commit: a30e16b
---

# Dual-binary black-box wire conformance suite

## Observed state

Existing Rust integration tests (`tests/integration/e2e_broker/`, `tests/integration/mcp_proxy.rs`, `tests/integration/launch_cli.rs`, `tests/integration/config_cli.rs`) invoke internal Rust crate types directly and cannot execute unchanged against an alternate compiled binary.

## Desired state

- `tests/conformance/` provides a standalone black-box Go test suite driven exclusively through the `AGENTELEGRAPH_BIN` executable path (plus optional `AGENTELEGRAPH_ORACLE_BIN` for live side-by-side comparison), covering MCP `initialize` + `tools/list` catalog exact match, all 6 MCP tools, all 9 REST endpoints, `Host`/`Origin` rejection, `policy.grants` non-disclosure, `ack` leases and redelivery, unread/ack-expiry alerts, closed-loop unread resolution, `mcp-proxy` broker-restart survival, PTY `launch` fixtures, all 12 harness hooks (`< 10 ms` p95 latency), and `config` subcommands.
- Cross-upgrade tests generate a populated `broker.sqlite3` database using the Rust binary (`migrations/0001`–`0017`), stop Rust, boot the Go binary against the same SQLite file, and verify identical `/query`, `/messages`, `session_secret`, and `Mcp-Session-Id` behavior with zero data loss.
- End-to-end adversarial secret-canary tests against the Go daemon drive live `register`, static identity auth, `send`, `ack`, `revoke`, `cancel-waiter`, `policy.denied`, federation auth rejection, and `tsnet` auth config with unique sentinel secrets and assert zero sentinel bytes appear across rotating `0o600` NDJSON file, `stdout`, and `AG_EVENTS` JetStream sinks.
- `dev/checks/go.nix` executes `tests/conformance/` against both `packages.<system>.agentelegraph` (Rust) and `packages.<system>.agentelegraph-go` (Go) inside `nix flake check` (sandboxed loopback only).

### Check

- `AGENTELEGRAPH_BIN=<rust> go test -race ./tests/conformance/...` and `AGENTELEGRAPH_BIN=<go> go test -race ./tests/conformance/...` both exit `0` with zero skipped parity assertions.
- `nix flake check` passes the dual-binary conformance check cleanly on Darwin and Linux.

## Transition

1. Author `tests/conformance/` black-box test helpers spawning `AGENTELEGRAPH_BIN` on ephemeral loopback ports with isolated `XDG_CONFIG_HOME`/`XDG_STATE_HOME`/`TMPDIR`.
2. Cover MCP catalog/tools, REST routes, policy/auth/security middleware, `mcp-proxy` restarts, hooks (`< 10 ms` benchmark), PTY launch fixtures, Rust→Go SQLite upgrade fixtures, and end-to-end Go daemon secret-canary event-log checks across live broker, federation, and `tsnet` auth paths.
3. Wire the dual-binary conformance check into `dev/checks/go.nix` and `dev/checks/default.nix`.
