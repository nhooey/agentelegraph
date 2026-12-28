# CLI, MCP tools, and configuration

## Running and inspecting the broker

Start the broker with its shipped defaults (`127.0.0.1:7337`, `/mcp`, WAL-mode SQLite):

```bash
agentelegraph serve
```

Check broker health, single-message delivery/ack status, active sessions, unread queues, threads, summaries, and live peer activity from the terminal:

```bash
agentelegraph status
agentelegraph status --json
agentelegraph status --message <message_id>
agentelegraph status --message <message_id> --json
agentelegraph query
agentelegraph query sessions --json
agentelegraph query sessions --verbose
agentelegraph query sessions --conversation-id <glob>
agentelegraph query messages --state pending --no-body
agentelegraph query threads --limit 25
agentelegraph query summary --group-by counts_by_state
agentelegraph unread
agentelegraph unread --include-body
agentelegraph activity
agentelegraph activity --window-seconds 900 --waiting-only --limit 50 --json
```

`agentelegraph unread` defaults to unauthenticated, metadata-only output and accepts `--include-body` when authenticated callers want message bodies.

Send, acknowledge, inspect history, wait for, or revoke messages directly from shell scripts or the terminal without invoking an LLM:

```bash
agentelegraph send <session_id> "Build is green"
agentelegraph send <session_id> "Run checks" --thread "Release" --idempotency-key release-42 --require-ack --ack-timeout-seconds 120
agentelegraph ack <message_id> started --note "Running integration suite"
agentelegraph messages --peer <session_id> --thread "Release" --since-id 10 --limit 25
agentelegraph wait --timeout 0
agentelegraph revoke <message_id>
```

Cancel parked `wait` listeners on demand while leaving pending messages intact in SQLite (scoped cancellation requires `session_secret`, and `--all` requires an operator admin token configured via `server.admin_token_env` or `server.admin_token_file`):

```bash
agentelegraph cancel-waiter <session_id> --secret "$AGENTELEGRAPH_SESSION_SECRET"
agentelegraph cancel-waiter --all --admin-token "$AGENTELEGRAPH_ADMIN_TOKEN"
agentelegraph cancel-waiter --all --admin-token "$AGENTELEGRAPH_ADMIN_TOKEN" --json
```

Preview a realistic peer exchange rendered with your effective `display` settings:

```bash
agentelegraph preview
agentelegraph preview --format terminal
agentelegraph preview --format markdown
```

## HTTP endpoints

Alongside Streamable HTTP MCP at `server.mcp_path` (default `/mcp`), the broker exposes local HTTP management endpoints:

| Endpoint | Purpose |
| --- | --- |
| `GET /healthz` | Liveness, SQLite readiness, active session count, pending message count, and channel subscriber count. |
| `POST /query` | Uniform read-only query endpoint across `sessions`, `messages`, `threads`, and `summary` views (`CommandEnvelope<QueryResponse>`, filtering sessions by `conversation_id` and projecting `conversation_id` / `metadata` when present; header auth required when `include_body: true` on `messages`). |
| `POST /sessions/register` | Hook/wrapper session registration accepting optional `conversation_id`, bounded string `metadata`, and `include_recent_messages`. |
| `GET /messages/{id}` | Authenticated single-message delivery and acknowledgment status scoped to `from_session` or `to_session` (header auth required). |
| `POST /messages/{id}/status` | Recipient-only acknowledgment progress update (`accepted`, `started`, `finished`, `failed`, optional `note`). |
| `POST /messages/send` | Zero-LLM direct or `to_filter` send supporting `idempotency_key`, `require_ack`, `ack_timeout_seconds`, `notify_if_unread_after_seconds`, and `wait_reply_seconds`. |
| `POST /messages/wait` | Zero-LLM non-blocking drain or bounded/blocking wait for inbound messages. |
| `POST /messages/revoke` | Sender-only cancellation of an unread pending message. |
| `POST /waiters/cancel` | Authenticated release of parked `wait` listeners (`session_secret` required for scoped `session_id` / `clean_exit: true`, and opt-in `server.admin_token_env` / `server.admin_token_file` required for `all: true`). |

## MCP tools

Every MCP tool returns a uniform `CommandEnvelope<T>` JSON payload carrying optional `caller_awareness` when the caller has still-pending outbound messages, waiting inbound messages mid-turn, or one-time `resolved_outbound` entries for previously surfaced unread messages.

- **`register`:** Registers or refreshes a session with `vendor`, `workspace`, optional `session_id` (auto-generated if omitted), optional `mode` (`listen`, `on-demand`, `send-only`), optional `description`, optional `supports_claude_channel`, optional `session_secret` (to re-bind across reconnects or claim a permanent `sessions.identities` entry), optional `conversation_id`, optional bounded string `metadata`, and optional `include_recent_messages` (capped at `50`); binds the calling Streamable HTTP MCP connection to that `session_id` and returns `session_secret`, `active_peers`, `unread_count`, and optional `recent_messages`.
- **`query`:** Uniform read-only query tool accepting a flat `view` (`sessions`, `messages`, `threads`, or `summary`, defaulting to `sessions`), session globs and facets (`session_id`, `conversation_id`, `vendor`, `workspace`, `mode`, `status`, `exclude_self`, `ttl_seconds`), message filters (`from_session`, `to_session`, `thread_id`, `state`, `ack_state`, `ack_expired`, `min_age_seconds`, `max_age_seconds`, `created_after_ms`, `created_before_ms`), plus `group_by`, `sort`, `limit`, and `include_body`; returns `conversation_id` and `metadata` on session rows when present and never marks `pending` messages as `delivered`.
- **`send`:** Persists a message to `to_session` (or multiple matching peers via `to_filter`—including `conversation_id` globs—with required `max_recipients` and optional `min_recipients`/`dry_run`), supports sender-scoped `idempotency_key` deduplication (single-recipient only), opt-in `require_ack` / `ack_timeout_seconds` crash-visible leases, delayed unread alerts via `notify_if_unread_after_seconds` (defaulting to `messages.default_unread_alert_after_seconds`, `0` for fire-and-forget), and single-call synchronous replies via `wait_reply_seconds`, enforces additive `policy.grants` when configured, rejects sender spoofing, immediately wakes any parked `wait` listener or Claude Code channel stream (completing a bounded `<= 50 ms` in-broker delivery handoff so immediately-consumed sends return `state: "delivered"` with zero `pending_outbound`), and triggers a configured `sessions.identities.<id>.wake_command` when the recipient is idle.
- **`wait`:** Returns pending messages immediately (`timeout_seconds: 0`) or blocks until messages arrive or `timeout_seconds` expires (`-1` or omitted waits indefinitely) for the connection's bound session (or an explicit `session_id` + `session_secret` on a secondary connection), atomically marking returned messages delivered (and re-queueing expired pre-start `unacked`/`accepted` `require_ack` messages first when `messages.redeliver_on_ack_timeout` is enabled, never auto-requeueing `started` messages).
- **`revoke`:** Cancels an unread pending message by `message_id` while preserving the audit record in SQLite.
- **`ack`:** Reports recipient acknowledgment progress (`accepted`, `started`, `finished`, `failed`) with an optional `note` (`<= 500` UTF-8 bytes) for `message_id`, atomically promoting a still-`pending` message (such as one pushed via MCP Channels) to `delivered` without draining other queued messages; on `require_ack` messages, `accepted` and `started` (including repeated heartbeats) renew `ack_deadline_at_ms`, while `finished` and `failed` clear it.

## Breaking-change migration

The consolidated six-tool MCP surface, uniform `POST /query` endpoint, and `agentelegraph query` CLI replace legacy read endpoints and verbose tool names with zero backwards-compatibility shims:

| Surface | Legacy name | Consolidated replacement |
| --- | --- | --- |
| MCP tool | `list_sessions` | `query` (`view: "sessions"`) |
| MCP tool | `send_message` | `send` |
| MCP tool | `revoke_message` | `revoke` |
| MCP tool | `wait_for_message` | `wait` |
| MCP tool | `ack_message` | `ack` |
| HTTP route | `GET /sessions` | `POST /query` (`{"view": "sessions"}`) |
| HTTP route | `GET /messages` | `POST /query` (`{"view": "messages", ...}` with session auth headers) |
| HTTP route | `GET /activity` | `POST /query` (`{"view": "messages", "include_body": false, ...}`) |
| CLI subcommand | `agentelegraph sessions` / `agentelegraph list` | `agentelegraph query` (plus `messages`, `unread`, and `activity` shortcuts) |

## Configuration

Inspect shipped defaults, print the YAML JSON Schema, validate configuration, or view the effective merged config:

```bash
agentelegraph config print-default
agentelegraph config schema
agentelegraph config check
agentelegraph config show
```

Configuration layers merge in order:

1. Shipped defaults (`config/defaults.yaml`, embedded in the binary).
2. Optional system YAML (`/etc/agentelegraph/config.yaml`, or overridden by `AGENTELEGRAPH_SYSTEM_CONFIG` / `--system-config`).
3. Sparse user overrides (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`).
4. Environment variables (`AGENTELEGRAPH__<SECTION>__<KEY>`).
5. CLI flags (`--host`, `--port`, `--mcp-path`, `--storage-backend`, `--db-path`, `--ttl-seconds`, `--log-level`).

The auto-generated JSON Schema serialized in YAML (`config/schema.yaml`, also printed by `agentelegraph config schema`) enables live editor autocomplete, hover docs, and validation via `yaml-language-server`.

### Multi-bot reliability, policy, and networking sections

- **`server`:** Configures `server.host` (loopback or private VPN IPv4/IPv6 address), `server.port`, `server.mcp_path`, `server.allowed_hosts` (additional allowed HTTP `Host` headers such as Tailscale MagicDNS hostnames), `server.allowed_origins` (fail-closed when empty), and opt-in `server.admin_token_env` / `server.admin_token_file` for `POST /waiters/cancel` with `all: true`; see [Networking](networking.md) for Tailscale and WireGuard topologies.
- **`plugins`:** Configures canonical storage backends under `plugins.storage.backend` and `plugins.storage.backends.sqlite.options.{db_path,busy_timeout_ms,synchronous}`, plus multiplexer title synchronization under `plugins.multiplexer.{sync_title,fallback,order}` (legacy `storage.*` and `launch.sync_mux_title` keys remain deprecated compatibility bridges).
- **`sessions.identities`:** Declares permanent named bot identities backed by `secret_env` or `secret_file` (never inline plaintext), optional `description`, `allow_takeover` (default `true`), `roles`, and operator-only idle wake settings (`wake_command` `argv` array, `wake_cooldown_seconds` default `30`, `wake_timeout_seconds` default `300`, and optional `wake_working_dir`).
- **`messages`:** Configures `default_ack_timeout_seconds` (default `60`), opt-in `redeliver_on_ack_timeout` (default `false`), `max_delivery_attempts` (default `3`), `default_unread_alert_after_seconds` (default `300`, `0` disables broker-wide), and `unread_alert_poll_interval_ms` (default `1000`, which also polls expired `started` ack leases even when `default_unread_alert_after_seconds` is `0`); `query` and `messages` return up to `100` rows by default and allow `--limit` up to `1000`.
- **`launch` and `hooks`:** Configure `launch.prompt_name` (`on-collision`), `launch.name_shorthand` (`true`), `launch.hook_pre_register` (`true`), `hooks.antigravity_pre_invocation_terminate` (`false`), and `hooks.antigravity_stop_repark` (`false`).
- **`policy`:** Configures additive, order-independent `policy.enforce` (default `false`) and `policy.grants` connecting `from` and `to` `role:<name>` or session-glob selectors with optional `broadcast: true`.

Example canonical sparse user configuration (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`):

```yaml
server:
  allowed_hosts: ["broker.tailnet.ts.net"]
  admin_token_env: "AGENTELEGRAPH_ADMIN_TOKEN"
plugins:
  storage:
    backends:
      sqlite:
        kind: sqlite
        options:
          synchronous: full
  multiplexer:
    sync_title: true
    fallback: osc2
hooks:
  antigravity_pre_invocation_terminate: false
  antigravity_stop_repark: false
```

See [Multi-bot workflows](multi-bot-workflows.md) for complete YAML examples and recipes.

### Storage durability and permissions

The SQLite database runs in WAL mode with `PRAGMA foreign_keys = ON` and `PRAGMA synchronous = FULL` by default (`plugins.storage.backends.sqlite.options.synchronous: full`, configurable to `normal` for lower per-commit fsync latency).
The database directory and file are restricted to the owning user (`u=rwx,go=` and `u=rw,go=`) on Unix.

### Display customization and piggybacked awareness footers

Message prefixes, emoji denoters, separators, header underlines, card framing (`display.frame_body`), and adaptive rule widths (`display.rule_max_width` capped at 120 columns when terminal width is known, and `display.rule_fallback_width` defaulting to 80 columns when unknown) are configurable under `display` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml`.
Framed message cards preserve sender newlines verbatim without manual hard wrapping so terminals and chat harnesses wrap paragraphs naturally.
Every authenticated broker command attaches optional `caller_awareness` data to `CommandEnvelope<T>` and appends a single compact awareness footer line when non-empty, giving callers synchronous visibility into still-pending outbound messages (before any timeout fires), mid-turn inbound unread counts, and one-time `resolved_outbound` closures for previously surfaced unread warnings.
Whenever a pending outbound message is actually displayed in an `⏳ Unread outbound` footer or emitted as a fired `⏳ ❯` unread-timeout alert, the broker records `unread_surfaced_at` in SQLite and emits a one-time `caller_awareness.resolved_outbound` entry (`✅ Read: #<id> → <peer>[: <thread>] (after <duration>)` for delivered messages or `↩️ Revoked: #<id> → <peer>[: <thread>]` for revoked messages) on the sender's next broker command (including across broker restarts and even when `display.outbound_unread_footer` is `false`), while silently delivered messages that were never shown as unread emit zero read-receipt noise.
Structured `caller_awareness.pending_outbound` JSON reports unconsumed pending outbound messages immediately regardless of age so agents know right away when a peer is `idle`, `stale`, `on-demand`, or mid-turn, while `display.outbound_unread_min_age_seconds` (default `30`, overridable to `0`) gates only the rendered human-facing footer so `0s ago` noise does not clutter terminal output:

| Config key | Default | Purpose |
| --- | --- | --- |
| `display.outbound_unread_footer` | `true` | Append a compact footer listing the caller's still-pending outbound messages (ID, recipient, thread, age, and live status). |
| `display.outbound_unread_min_age_seconds` | `30` | Minimum message age in whole seconds before a pending outbound message appears in the rendered footer (`0` includes all immediately). |
| `display.outbound_unread_max_items` | `5` | Maximum individual pending outbound items rendered before collapsing the remainder into `+N more`. |
| `display.inbound_unread_footer` | `true` | Append the caller's mid-turn pending inbound unread count when greater than zero. |

### Unread timeout alerts

Every `send` schedules a one-shot unread-timeout alert after `300` seconds by default (`messages.default_unread_alert_after_seconds`), accepts `notify_if_unread_after_seconds: 0` for fire-and-forget messages, and polls storage every `messages.unread_alert_poll_interval_ms` (`1000` ms).
Synthetic unread-timeout alerts render with `display.unread_alert_prefix` (default `"⏳ ❯"`, for example `⏳ ❯ Unread after 5m: 🤖·<to_session>  🔖·<id> (still pending, <recipient_status>)`) and never schedule follow-up alerts, preventing alert loops.
Alerts are suppressed automatically when the original message is already delivered or revoked, or when the sender is `send-only` or inactive/expired.
When an unread-timeout alert arrives (or beforehand via `caller_awareness` countdowns), inspect `unread_alert_at` and `unread_alert_sent_at` through `query`, `POST /query`, `agentelegraph query messages`, `agentelegraph messages`, or `agentelegraph unread`, then follow up or call `revoke` if the message is still pending.

## Session correlation, transcripts, and privacy

### `conversation_id` and session `metadata` contract

`register` (MCP and `POST /sessions/register`) accepts optional `conversation_id` (`<= 256` UTF-8 bytes, no control characters) and optional string-to-string `metadata` (`<= 16` entries, keys `<= 64` UTF-8 bytes without leading/trailing whitespace or control characters, values `<= 512` UTF-8 bytes).
Both fields are returned on `register` (`session` and `active_peers`), MCP `query` (`view: "sessions"`), HTTP `POST /query`, and `agentelegraph query sessions --json` whenever populated, and omitted from JSON payloads when unset or empty.
On secret-authenticated reconnects or takeovers, omitting `conversation_id` preserves the stored value and supplied `metadata` keys merge on top of stored entries while enforcing the 16-entry cap.
Filter peers by conversation ID glob with MCP `query` (`conversation_id`), HTTP `POST /query` (`sessions.conversation_id`), `agentelegraph query sessions --conversation-id <glob>`, MCP `send` (`to_filter.conversation_id`), or `agentelegraph send --filter-conversation-id <glob>`.
Default `agentelegraph query` terminal tables omit long conversation IDs to stay compact; pass `--verbose` (`-v`) to display the `CONVERSATION` column (plus `METADATA` when any matching peer carries metadata).

### Automatic harness injection and fallback

Harness hooks, plugins, and `agentelegraph launch` inject native conversation IDs and safe local multiplexer pane keys (`tmux_pane` from `TMUX_PANE`) without overwriting explicit non-empty values:

| Harness | `conversation_id` source | Auto-injected `metadata` keys | Mechanism |
| --- | --- | --- | --- |
| Antigravity CLI | `ANTIGRAVITY_CONVERSATION_ID` (fallback: hook payload `conversationId`) | `tmux_pane` | `PreToolUse` `"overwrite"` and HTTP pre-registration |
| Claude Code | Hook payload `session_id` | `transcript_path`, `tmux_pane` | `PreToolUse` `"updatedInput"` and HTTP pre-registration |
| OpenCode | `input.sessionID` | `tmux_pane` | `tool.execute.before` and `session.created` plugin hooks |
| Codex | `CODEX_THREAD_ID` (fallback: rollout session ID under `$CODEX_HOME/sessions/`) | `rollout_path`, `tmux_pane` | Rollout extraction wired through `agentelegraph launch` |

Hook metadata sanitization strips control sockets (`TMUX`) and secret-like keys (`secret`, `token`, `password`, `credential`, `api_key`, `auth`, `bearer`, `cookie`, `csrf`).
When hooks are inactive or harness environment variables are absent, `conversation_id` and `metadata` remain optional and `register` succeeds cleanly without them.

### Coordinator transcript resolution and status-line joins

Local coordinators and status-line tools inspect peers via `query` (`view: "sessions"`), `POST /query`, or `agentelegraph query sessions --json` to resolve transcripts and join rows deterministically:

- **Antigravity CLI:** Resolve the peer transcript read-only at `~/.gemini/antigravity-cli/brain/<conversation_id>/.system_generated/logs/transcript.jsonl` (relative to `$HOME` or the configured Antigravity app-data directory) without granting `--mode auto`, and render local clickable `conversation://<conversation_id>` links in coordinator summaries.
- **Claude Code:** Open the local JSONL transcript path reported in `metadata.transcript_path` when present.
- **Codex:** Open the local rollout JSONL path reported in `metadata.rollout_path` when present.
- **Multiplexer and status-line join keys:** Join `tmux` pane inventories and status-line rows onto live broker sessions using `conversation_id` as the primary key and `(workspace, session_id)` as the fallback when `conversation_id` is absent.

### Local privacy guardrails

> [!IMPORTANT]
> `conversation_id` and session `metadata` stay inside the local user-owned SQLite database (`0o600` file inside a `0o700` `$XDG_DATA_HOME` directory) served over loopback (`127.0.0.1` by default, or an explicitly configured private VPN per [Networking](networking.md)).
> Broker `tracing` logs never dump arbitrary session `metadata` values or `session_secret` values at `INFO` level.
> Never copy local conversation IDs, transcript paths, or home-directory paths into public git commits, pull requests, issues, or external logs.
