---
id: cli-config-proxy-and-hooks-fixes-goal
state: implemented
needs:
  - logging-archive-cli-display-overrides-and-unified-mux
  - mcp-proxy-and-pty-launch-reliability
  - hooks-state-client-credentials-and-setup-hardening
---

# CLI, config, proxy, and hooks fixes

Repairs broken CLI flags, `slog` wiring, `archive` path expansion, unified multiplexer title sync, `mcp-proxy` reconnect recovery, PTY exit cleanup, hook state concurrency, and `setup` config generators.

## Desired state

- **Accurate CLI and logging behavior:** `logging.level` and `--log-level` configure `slog.SetDefault` on `stderr`, `agentelegraph archive` lives under `internal/cli/archive_cmd.go` with `~/` expansion on `bbolt_path` and `archive.dir`, `DisplayFormatFromConfig` honors explicit `""` overrides, `activity` breaks sort ties deterministically, and `unread` supports `--no-body`.
- **Single multiplexer title boundary (`internal/mux`):** `launch`, `hooks`, and `session-title` delegate to leaf package `internal/mux`, honoring `multiplexer.{sync_title,fallback}`, `--` option termination in `tmux rename-window`, a bounded `500ms` timeout, and OSC 2 fallback.
- **Resilient `mcp-proxy` and PTY launch:** `mcp-proxy` honors `UpstreamSSEReadTimeout`, resets `rt.sseStarted` on relay exit, parses WHATWG SSE and POST-SSE notifications, dispatches downstream notifications asynchronously, exits cleanly on broken stdout pipes, clamps `WaitForHealthz` deadlines, and preserves `conversation_id` and `metadata` on rebind; PTY launches cancel waiters on non-banner `agy` exit and scrub `AGENTELEGRAPH_LAUNCH_RESUME_TOKEN` from nested fresh launches.
- **Safe hook state, credentials, and setup:** Credential lookup compares `UpdatedAtMs` across harness directories, `internal/client/` owns canonical locked surface state (removing `internal/launch`'s import of `internal/hooks`), `timing.go` tolerates negative clock skew, hooks preserve `AppDataDir` with one config load per invocation, `workarounds/version.go` and `core.ShellQuote` eliminate duplicated version and shell-quoting helpers, and `setup` preserves TOML comments via `pelletier/go-toml/v2/unstable.Parser`, forwards `--config`/endpoint flags, deduplicates `--clients`, and renders XML-escaped `launchd` plists.

### Check

- `go test -race ./internal/mux/... ./internal/cli/... ./internal/proxy/... ./internal/launch/... ./internal/hooks/... ./internal/client/... ./internal/setup/... ./cmd/agentelegraph/...` passes unit and regression tests for every fixed surface.
- `agentelegraph serve --log-level debug` emits `slog.Debug` records to `stderr`, and `agentelegraph archive status` resolves `~/` defaults cleanly.

## Scope boundaries

### Non-Goals

- Top-level config schema changes (`multiplexer.*`, `parseEnvScalarOrYAML`, `flags.go` cleanup) are owned by [03 Config surface and Nix single-source collapse](<../03 Config surface and Nix single-source collapse/_0-overview.md#desired-state>).
- `push-bridge` HTTP wait simplification and OpenCode plugin fixes are owned by [04 Go and OpenCode deep simplification](<../04 Go and OpenCode deep simplification/_0-overview.md#desired-state>).

## Leaves

- [01 Logging archive CLI display overrides and unified mux](<01 Logging archive CLI display overrides and unified mux.md>): `slog` level wiring, `archive` move and `~/` expansion, `DisplayFormatFromConfig` `""` overrides, `activity`/`unread` fixes, and `internal/mux` extraction.
- [02 MCP proxy and PTY launch reliability](<02 MCP proxy and PTY launch reliability.md>): SSE timeout/parser/restart recovery, async notification queue, stdout pipe cancel, metadata rebind, `WaitForHealthz` clamp, PTY non-banner cancel, and resume-token scrub.
- [03 Hooks state client credentials and setup hardening](<03 Hooks state client credentials and setup hardening.md>): credential `UpdatedAtMs` comparison, canonical locked surface state, clock-skew tolerance, single hook config load, `claude-post-*` merge, comment-preserving TOML merge, endpoint forwarding, `--clients` dedup, and XML-safe plist rendering.
