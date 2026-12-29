---
state: implemented
needs:
  - native-cli-subcommands-and-fast-harness-hooks
touches:
  - internal/proxy/
  - internal/launch/
  - internal/cli/
observed-commit: a30e16b
---

# Reconnect mcp-proxy PTY launch and push-bridge

## Observed state

`src/proxy/`, `src/launch/`, `src/cli/daemon/push_bridge/`, and `src/cli/harness/session_title.rs` implement the stdio-to-Streamable-HTTP reconnect proxy, Unix PTY launcher (`portable-pty 0.9` + `rustix 1`), `session-title`, and Antigravity App `push-bridge` in Rust, paired with tracked `plugins/{antigravity,claude,codex,grok,opencode}` manifests.
No Go `mcp-proxy`, PTY launcher, or `push-bridge` implementation exists.

## Desired state

- `internal/proxy/` implements `agentelegraph mcp-proxy` speaking JSON-RPC 2.0 NDJSON on `stdin`/`stdout` and Streamable HTTP MCP upstream with single-flight `/healthz` reconnect, silent `broker_restarting: true` wait recovery, `X-Agentelegraph-Internal-Rebind` session restoration, cached credential injection outside mutexes, Claude SSE notification relay, and Antigravity display queue handoff.
- `internal/launch/` implements `agentelegraph launch` using `github.com/creack/pty` (`v1.1.24`) and `golang.org/x/term` (`v0.49.0`) with raw TTY restore on exit, `SIGWINCH` resize propagation (`pty.InheritSize`), `/dev/tty` session-name prompting and shorthand expansion, stream matcher and exit banner, `tmux`/OSC 2 title synchronization, `--check-broker` `/healthz` preflight, `--no-agentelegraph` bypass, and Antigravity exit-hang workaround parity.
- `agentelegraph session-title` and `agentelegraph push-bridge` (`--harness antigravity-app`, `--once`, bounded `agentapi` timeout) work verbatim with tracked `plugins/antigravity/`, `plugins/claude/`, `plugins/codex/`, `plugins/grok/`, and `plugins/opencode/` manifests without modifying plugin schemas.

### Check

- `go test -race ./internal/proxy/... ./internal/launch/...` passes reconnect-across-broker-restart tests, `broker_restarting` wait recovery, PTY interactive resize/exit/signal tests reusing `tests/fixtures/launch/*.sh` and `tests/fixtures/agy/*.sh`, and `push-bridge --once` tests.

## Transition

1. Port `internal/proxy/` state machine and Streamable HTTP/SSE transport with single-flight reconnect and cached credential lookup mirroring `src/proxy/`.
2. Port `internal/launch/` PTY runner (`creack/pty` + `golang.org/x/term`), stream matcher, prompt logic, exit banner, and `tmux`/OSC 2 title sync mirroring `src/launch/`.
3. Wire `mcp-proxy`, `launch`, `session-title`, and `push-bridge` into `internal/cli/` and validate against tracked `tests/fixtures/{launch,agy}/` shell fixtures.
