---
state: implemented
needs:
  - native-cli-subcommands-and-fast-harness-hooks
  - reconnect-mcp-proxy-pty-launch-and-push-bridge
---

# CLI hooks proxy and PTY launch

Implement the full `agentelegraph` command-line surface (`spf13/cobra` `v1.10.2`), all 12 fast-path Claude/Antigravity/Codex harness hooks meeting a strict `< 10 ms` p95 cold-start budget via lazy daemon wiring, the race-free `mcp-proxy` reconnect proxy, PTY `launch` (`creack/pty` `v1.1.24`), `setup`, and `push-bridge` inside the single Go binary while reusing all tracked `plugins/` verbatim.

## Desired state

- `cmd/agentelegraph/` exposes all 19 subcommands (`serve`, `status`, `activity`, `query`, `unread`, `send`, `wait`, `revoke`, `ack`, `messages`, `cancel-waiter`, `config`, `hook`, `setup`, `launch`, `mcp-proxy`, `preview`, `session-title`, `push-bridge`) with flag, alias, exit-code, and `--json` output parity.
- Short-lived CLI and `agentelegraph hook` invocations perform zero `nats-server`, `tsnet`, or SQLite initialization, executing `PreToolUse`, `PostToolUse`, `SessionStart`, `PreInvocation`, `PostInvocation`, and `Stop` hooks in `< 10 ms` p95.
- `agentelegraph mcp-proxy`, PTY `agentelegraph launch`, `agentelegraph setup`, and `agentelegraph push-bridge` reuse tracked `plugins/{antigravity,claude,codex,grok,opencode}` and `skills/agentelegraph/SKILL.md` verbatim with full restart recovery, terminal resize (`SIGWINCH`), Antigravity workaround parity, and multiplexer title sync.

### Check

- `go test -race ./cmd/... ./internal/cli/... ./internal/hooks/... ./internal/proxy/... ./internal/launch/... ./internal/setup/...` passes all CLI, hook, proxy, and PTY fixture tests.
- Automated cold-start hook benchmark measures `agentelegraph hook` invocations at `< 10 ms` p95.

## Scope boundaries

### Non-Goals

- Dual-binary Rust-vs-Go conformance runs, `systemd-nspawn` chaos tests, and default package cutover (owned by `conformance-chaos-testing-and-cutover-goal`).

## Leaf split

- `01 Native CLI subcommands and fast harness hooks.md`: `spf13/cobra` CLI tree, lazy daemon boot, `setup` manifest generator, and all 12 `< 10 ms` Claude/Antigravity/Codex hook subcommands.
- `02 Reconnect mcp-proxy PTY launch and push-bridge.md`: stdio-to-Streamable-HTTP `mcp-proxy`, `creack/pty` `launch` wrapper, `session-title`, and `push-bridge` reusing tracked `plugins/`.
