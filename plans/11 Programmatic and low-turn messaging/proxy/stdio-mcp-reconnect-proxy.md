---
state: implemented
needs:
  - race-free-parallel-register-and-wait
touches:
  - src/proxy/mod.rs
  - src/proxy/state.rs
  - src/proxy/transport.rs
  - src/cli/mcp_proxy.rs
  - src/cli/mod.rs
  - src/lib.rs
  - src/config/model.rs
  - config/defaults.yaml
  - config/schema.yaml
observed-commit: dfa6202
---

# Zero-LLM stdio MCP reconnect proxy

## Observed state

Every harness (`plugins/harnesses/antigravity/mcp_config.json`, `plugins/harnesses/claude/.mcp.json`, `plugins/harnesses/codex/.mcp.json`) connects directly to the broker's Streamable HTTP endpoint (`http://127.0.0.1:7337/mcp`).
When the broker restarts (for example during a Nix system switch or `launchctl` restart), `src/server/http.rs` drains every parked `wait_for_message` listener with `WaitOutcome::BrokerRestarting` (`cancelled: true, broker_restarting: true`) and cancels MCP SSE streams.
Each connected harness treats that response or transport drop as a completed tool call, waking the LLM across every active session just to re-bind and re-park `wait_for_message` (often hitting `ECONNREFUSED` during the restart window and spending multiple recovery turns).

## Desired state

- **Per-harness stdio-to-Streamable-HTTP MCP proxy (`agentelegraph mcp-proxy`):**
  - `src/cli/mod.rs` exposes `agentelegraph mcp-proxy` accepting `BrokerUrlArgs` (`--config`, `--host`, `--port`, `--mcp-path`) plus optional reconnect tuning flags (`--reconnect-timeout-seconds`), speaking JSON-RPC 2.0 NDJSON over `stdin`/`stdout` to the parent harness and Streamable HTTP MCP (via `McpHttpClient` and `BrokerClient`) to the local broker.
  - Pure proxy state machine in `src/proxy/state.rs` tracks the downstream `initialize` capabilities, upstream `Mcp-Session-Id`, observed session identity (`session_id`, `vendor`, `workspace`, `mode`, `session_secret`, refreshed from `register` / `wait_for_message` responses and local XDG state cache), and in-flight requests.
- **Silent broker-restart recovery for parked listeners (`0` LLM turns):**
  - When an upstream `wait_for_message` (or `wait`) call returns `broker_restarting: true` or fails with a transient transport/HTTP restart error (`ECONNREFUSED`, EOF, HTTP `404` session-not-found, `502`, or `503`), `agentelegraph mcp-proxy` suppresses the restart envelope from downstream `stdout`, waits for `GET /healthz` recovery with bounded exponential backoff up to `proxy.reconnect_timeout_seconds` (default `30 s` in `config/defaults.yaml`), re-initializes the upstream MCP session when needed, re-binds with the cached `session_id` + `session_secret` (or re-registers if storage was reset), adjusts any finite `timeout_seconds` by elapsed wall-clock time (keeping `-1` infinite), and transparently resumes `wait_for_message`.
  - Genuine message delivery (`messages` non-empty), normal timeout (`timed_out: true`), explicit external cancellation (`cancelled: true` with `broker_restarting: false`), and permanent domain errors (`UnauthorizedSession`) forward downstream immediately without retry.
  - If the broker stays unreachable past `proxy.reconnect_timeout_seconds`, the proxy returns a structured error downstream instead of hanging indefinitely.
- **Claude Code MCP Channels SSE relay across restarts:**
  - When the downstream client advertises `claude/channel` or calls `register` with `supports_claude_channel: true`, `agentelegraph mcp-proxy` maintains an upstream `GET /mcp` SSE subscription, forwards every `notifications/claude/channel` notification downstream over `stdout`, and transparently re-opens `GET /mcp` plus re-registers the peer after any broker restart with zero LLM turns.
- **Safe idempotency boundary and clean shutdown:**
  - Read-only `list_sessions` / `query`, idempotent `register` (with `session_secret`), `revoke_message` / `revoke`, and `wait_for_message` / `wait` may retry transparently across a broker restart; `send_message` / `send` retries ONLY when the connection failed before request bytes were sent, never after mid-flight transmission.
  - Downstream `notifications/cancelled` immediately cancels the matching upstream request, and downstream `stdin` EOF triggers upstream `notifications/cancelled`, `DELETE /mcp`, and a scoped `POST /waiters/cancel` (`clean_exit: true`) before the proxy exits cleanly with code `0`.

## Transition

- Add `proxy.reconnect_timeout_seconds`, `proxy.initial_backoff_ms`, and `proxy.max_backoff_ms` defaults to `config/defaults.yaml`, `config/schema.yaml`, and `src/config/model.rs`.
- Create `src/proxy/` separating the pure state/retry/timeout-budget machine (`src/proxy/state.rs`) from the async stdio and `McpHttpClient` / `BrokerClient` shell (`src/proxy/transport.rs`, `src/proxy/mod.rs`), and export it from `src/lib.rs`.
- Add `Command::McpProxy` in `src/cli/mod.rs` and `src/cli/mcp_proxy.rs`.
- Add unit tests for `src/proxy/state.rs` (restart interception, bounded timeout subtraction, non-retry of mid-flight `send_message`, genuine cancel passthrough) and end-to-end integration tests spinning up a live broker, parking `wait_for_message` through `mcp-proxy`, restarting the broker on the same port, sending a peer message, and asserting seamless delivery with zero restart envelopes leaked downstream plus clean waiter cancellation on `stdin` EOF.
