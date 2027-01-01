# Development and testing

## Flake checks and formatting

```bash
nix fmt
nix flake check
```

Enter the default development shell with `nix develop` (or `direnv`), or enter the opt-in analysis shell with `nix develop .#analysis`.

## Guardrails and architectural boundaries

- **Static lints and pure-Go single-binary hygiene:** `nix/go.nix` builds `packages.<system>.agentelegraph` with `CGO_ENABLED=0`, `-trimpath`, `-ldflags "-s -w"`, and `ts_omit_*` tags (plus `packages.<system>.agentelegraph-slim` with `-tags notsnet`).
  `nix flake check` runs `go test -race ./...`, `go test -tags notsnet -race ./internal/tailnet/...`, black-box `tests/conformance/...`, and `golangci-lint run --config .golangci.yml ./...` completely offline against vendored Go modules.
- **Lazy hook startup budget:** Short-lived CLI and `agentelegraph hook` invocations avoid initializing `bbolt`, embedded `nats-server`, or `tsnet` so harness hooks complete well under `< 10 ms` p95 cold-start latency.
- **Internal `HarnessAdapter` boundary:** Coding harnesses (`antigravity`, `claude-code`, `codex`, `grok`, `opencode`) live under `internal/core/` and `internal/hooks/` rather than external stdio JSON-RPC plugins so interactive hooks stay within the `< 10 ms` latency budget and PTY launch orchestration (`creack/pty`) retains direct in-process byte-stream access.
- **Storage parity and tiered archival:** `internal/storage/bbolt` persists versioned (`format_version: 1`) deterministic stdlib JSON DTOs inside a single `0o600` `bbolt` database paired with a bounded in-memory `core.BrokerState` write-through cache, `internal/storage/archive` seals terminal messages into monthly `zstd`-compressed NDJSON partitions (`YYYY-MM.ndjson.zst`) with `YYYY-MM.meta.json` sidecar manifests for `O(1)` time-range and ID-range pruning (fsyncing sealed partitions before deleting archived IDs from `bbolt` and compacting), and `internal/storage/tiered` composes them behind the uniform `BrokerStore` contract verified against `InMemoryStore` via `pgregory.net/rapid` stateful differential property tests.
- **Compact six-tool MCP catalog:** `internal/protocol/` exposes six flat Draft 2020-12 MCP tools (`register`, `query`, `send`, `revoke`, `wait`, `ack`) with zero `$defs`, `$ref`, `oneOf`, or `anyOf` keys and a `<= 4,900 B` serialized catalog cap (including quoted-metadata `toolSummary` templates) so Antigravity CLI's 20k-token customization budget does not evict `agentelegraph` tools.
- **Command envelope and bounded awareness piggyback:** Every authenticated broker command returns `CommandEnvelope` with optional `caller_awareness`, omitting `caller_awareness` and leaving `rendered` untouched when empty, bounding per-command outbound/inbound awareness lookups via `display.outbound_unread_max_items`, and keeping structured `caller_awareness.pending_outbound` JSON immediate while filtering rendered footers via `display.outbound_unread_min_age_seconds` (default `30`).
- **Metadata-only CLI defaults and display escaping:** `agentelegraph unread` defaults to `include_body: false` (unauthenticated, metadata-only) with an explicit `--include-body` opt-in, matching `agentelegraph status`, `agentelegraph activity`, and `agentelegraph query` as fail-safe operator triage commands.
- **Secret-reference-only Nix configuration:** `nix/modules/common-options.nix` exposes typed `plugins`, `messages`, `policy`, `display`, `storage`, `federation`, `tailscale`, `eventLog`, and `sessions.identities.<name>` options serialized into `--system-config` YAML via `pkgs.formats.yaml`, accepting only mutually exclusive `secretEnv` or `secretFile` references so plaintext credentials are never written to world-readable `/nix/store`.
- **Durable timeout alerts and anti-loop invariants:** `ClaimDueUnreadAlerts` and `ClaimDueAckExpiryAlerts` stamp their sent-at columns atomically inside store transactions so due alerts fire at most once per pending message or `started` lease period across concurrent ticks and broker restarts.
  Synthetic alerts originate from `BrokerSystemSessionID` (`"_broker"`), carry `agentelegraph.kind = "unread_timeout_alert"` or `"ack_timeout_alert"` metadata with no unread alert deadline (`require_ack: false`, no idempotency key) to prevent recursive alert loops, and suppress delivery for synthetic messages as well as unregistered, `send-only`, and inactive senders.
- **HTTP security middleware, MCP session persistence, and authenticated waiter cancellation:** `internal/server/` enforces fail-closed `Host` and `Origin` validation, bounded request bodies, and `Mcp-Session-Id` ownership epochs.
  `internal/server/mcp_sessions.go` wraps `modelcontextprotocol/go-sdk`'s public `mcp.StreamableServerTransport` with store-backed `Mcp-Session-Id` restoration across broker restarts (tracking upstream `modelcontextprotocol/go-sdk#148`).
  `POST /waiters/cancel` requires `session_secret` (in JSON or `X-Agentelegraph-Session-*` headers) for scoped `session_id` cancellation and `clean_exit: true`, and gates `all: true` behind an opt-in operator admin token (`server.admin_token_env` / `server.admin_token_file`, disabled by default).
- **Embedded NATS Leaf Node federation and `tsnet`:** `internal/natsfed/` embeds `nats-server/v2` with JetStream `FileStorage` (`FED_OUT`, `FED_RELAY`, and optional local `AG_EVENTS`), per-peer subject-prefix ACLs, and UUIDv7 `MsgID` deduplication.
  `internal/tailnet/` provides opt-in userspace `tsnet` listeners and dialers guarded by `LocalClient.WhoIs` and Tailscale Grants, bridging `nats-server`'s `LeafNodeOpts` over an ephemeral `127.0.0.1:0` loopback splice so `nats-server` needs no fork for custom listener or dialer hooks.
- **Downstream-agnostic CloudEvents 1.0 event log:** `internal/eventlog/` emits validated Draft 2020-12 CloudEvents 1.0 NDJSON records (`schemas/events/v1/*.schema.json`) with `event_log.include_body: false` by default (`body_bytes` and `body_sha256` metadata only, opt-in `include_body: true`), structural secret exclusion, and rotating files that enforce `0o700` parent directories and `0o600` file permissions on open and across every rotation (plus `stdout` and optional local JetStream sinks).
- **Flat wildcard glob semantics:** `internal/core/` compiles session, workspace, thread, and policy `*`/`?` patterns with `github.com/gobwas/glob` without a path separator so `*` matches across `/` (supporting workspace globs such as `*/agentelegraph`).
- **Antigravity plugin hook schema:** `plugins/antigravity/hooks.json` places its six lifecycle events under a top-level named `"agentelegraph"` group rather than Claude Code's `"hooks"` wrapper so `agy plugin validate --strict plugins/antigravity` passes with zero hook-naming warnings, while keeping the optional `"logo"` field unset in `plugins/antigravity/plugin.json`.
- **Low-turn HTTP pre-registration, `bindBarrier`, and scoped `wait_reply_seconds`:** Hook subprocesses pre-register via loopback `POST /sessions/register` (caching `session_secret` at `0o600` rather than opening throwaway MCP sessions) and bind `Mcp-Session-Id` lazily on the first authenticated MCP call, serializing concurrent `register` and tool calls on one connection through a per-connection `bindBarrier`.
  Synchronous single-recipient `send(..., wait_reply_seconds: N)` registers a non-superseding scoped reply waiter (`DrainMatchingReply`) so background `listen` waiters stay parked undisturbed.
- **Per-harness `agentelegraph mcp-proxy` retry boundary and zero-echo rendering:** `agentelegraph mcp-proxy` runs per harness over stdio so stdin EOF cancels waiters immediately on `/exit` without a second supervised daemon, transparently resuming only safe operations (`wait`, `register` with `session_secret`, `query`, `revoke`, and `GET /mcp` SSE) while never retrying `send` once bytes cross the socket.
  Programmatic-display harnesses render broker cards natively (`metadata.user_markdown` flushed via a per-conversation side-buffer in Antigravity `PostInvocation`/`PreInvocation`, `PostToolUse` `systemMessage` in Claude Code, and TUI toasts in OpenCode) with `echo_rendered: false` and omitted `rendered` Markdown strings.
- **Antigravity CLI hook contracts and canary-tracked push delivery:** Antigravity `PreToolUse` argument mutation uses `"overwrite"` (not `"updatedInput"`), `PreInvocation` zero-turn termination with `metadata.user_markdown` is opt-in and gated for `agy >= 1.5.29`, and `agy` CLI `listen` mode keeps parked `wait(background: "always")` plus PTY `ExitBannerWatcher` (while Antigravity App offers an opt-in `sidecar.json` `agentapi` bridge) because `agy` CLI exposes no documented `ConversationService` message-injection RPC, MCP push channel, or CLI sidecar runtime.
  `check-agy-workarounds` (`mcp-push-channel-capability` and `sidecar-agentapi-availability`) tracks those upstream capabilities mechanically so native push delivery can replace parked listeners and `ExitBannerWatcher` once upstream ships a documented push interface.
- **Grok Build CLI plugin layout, hooks, and `[plugins].enabled` contract:** `plugins/grok/plugin.json` uses the portable `agent-plugins.org` v1.1.0 root layout with explicit `"mcpServers": "./mcp.json"` and `"hooks": "./hooks.json"` manifest overrides (because `grok` defaults to `.mcp.json` and `hooks/hooks.json`), and `agentelegraph setup --clients grok` non-destructively merges `"agentelegraph"` into `[plugins].enabled` in `~/.grok/config.toml` via `github.com/pelletier/go-toml/v2` because plugins under `~/.grok/plugins/` are auto-trusted but stay disabled until enabled in `config.toml`.
  `internal/hooks/grok.go` reuses `harness.PreToolUseHookSchemaClaudeCode` and `internal/hooks/lifecycle.go`, keeps `display.DisplayCapabilitySkillEcho` (since `grok` `PostToolUse` does not render `systemMessage` cards), and resolves manual `/rename` titles from `$GROK_HOME/sessions/<encoded-cwd>/<uuid>/summary.json` with a `<= 255`-byte `net/url` direct path and bounded `.cwd` fallback scan.
- **Deterministic test architecture:** Unit and `pgregory.net/rapid` differential suites run under `go test -race ./...`, black-box HTTP/MCP/CLI/canary conformance runs under `tests/conformance/...`, and structured display IRs separate typed layout assertions from golden outputs.

## Live four-agent integration test

Run a real end-to-end ring relay across Nix-packaged `claude`, `agy`, `codex`, and `opencode` CLIs against an ephemeral local broker:

```bash
nix run .#integration-test
```

Pass `-- --agents claude,codex --keep-temp` to run a subset or preserve per-agent logs and state for inspection.

## Declarative multiplexer integration test driver

Run the declarative `plan` -> `apply` -> `verify` -> `teardown` integration suite in an isolated `tmux` server (`agentelegraph-mux-e2e --help`):

```bash
nix run .#mux-integration-test -- --help
nix run .#mux-integration-test -- run --backend tmux --scenario mock
```

## Upstream `agy` workaround retirement canaries

Verify whether tracked upstream Antigravity CLI (`agy`) bugs still reproduce in the installed `agy` binary against an isolated local mock MCP server (`check-agy-workarounds --help`):

```bash
nix run .#check-agy-workarounds -- --dry-run --json
nix run .#check-agy-workarounds -- --check all
```

Exit code `0` means the upstream bugs still reproduce (keep the workarounds), `1` means one or more bugs are fixed (and prints which workaround files can be removed), and `2` means the probe was inconclusive.
