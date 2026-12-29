---
state: implemented
needs:
  - streamable-http-mcp-catalog-and-rest-endpoints
touches:
  - cmd/agentelegraph/
  - internal/cli/
  - internal/client/
  - internal/hooks/
  - internal/setup/
observed-commit: a30e16b
---

# Native CLI subcommands and fast harness hooks

## Observed state

`src/cli/`, `src/client/`, `src/hooks/`, and `src/setup/` implement 19 top-level CLI subcommands (including 12 `hook` subcommands across Claude Code, Antigravity, and Codex, plus `setup` for seven CLI and desktop clients) in Rust over `clap 4` and `reqwest 0.12`.
No Go CLI entrypoint, fast-path hook dispatcher, or setup generator exists.

## Desired state

- `cmd/agentelegraph/main.go` and `internal/cli/` implement all CLI subcommands and flags via `github.com/spf13/cobra` (`v1.10.2`), matching Rust `src/cli/args.rs` flag names, aliases, mutual-exclusion rules, default serve behavior, `--json` envelopes, and exit codes (including `config check` exit `2` on validation failure).
- Short-lived CLI and `hook` paths initialize strictly lazily—delegating `serve` exclusively to `internal/server.RunDaemon` without constructing `nats-server`, `tsnet.Server`, or `SqliteStore` on any non-daemon subcommand—so `agentelegraph hook` invocations complete in `< 10 ms` p95 on local hardware.
- `internal/hooks/` implements all 12 harness hook commands (`claude-session-start`, `claude-prompt-submit`, `claude-pre-register`, `claude-post-register`, `claude-post-wait-for-message`, `antigravity-session-start`, `antigravity-prompt-submit`, `antigravity-pre-register`, `antigravity-post-register`, `antigravity-post-invocation`, `antigravity-stop`, `codex-check-session`), preserving exact protojson/Claude JSON envelopes, XDG `0o600` credential caching, and Antigravity display queue draining.
- `internal/setup/` generates client configs, shared skill installs (`skills/agentelegraph/SKILL.md`), and optional `launchd` plists (`nix/modules/launchd-agent.plist.in`) across `agents-window`, `agy`, `claude`, `claude-desktop`, `codex`, `grok`, and `opencode` with `--dry-run` and `--direct-http` parity.

### Check

- `go test -race ./cmd/... ./internal/cli/... ./internal/client/... ./internal/hooks/... ./internal/setup/...` verifies every CLI subcommand, flag conflict, hook JSON output schema, credential cache permission (`0o600`), and `setup --dry-run` plan.
- Benchmark test invokes compiled `agentelegraph-go hook claude-pre-register` and `antigravity-pre-register` over 50 cold process starts and asserts p95 wall-clock latency `< 10 ms`.

## Transition

1. Build `internal/client/` thin `net/http` client helpers and XDG credential/state-store resolution matching `src/client/` and `src/hooks/state_store.rs`.
2. Wire the `spf13/cobra` command tree in `cmd/agentelegraph/` and `internal/cli/` delegating `serve` to `internal/server.RunDaemon` so short-lived CLI and hook subcommands stay completely isolated from daemon initialization.
3. Port all 12 hook handlers in `internal/hooks/` and the data-driven setup registry in `internal/setup/`, adding unit tests and the `< 10 ms` cold-start hook benchmark.
