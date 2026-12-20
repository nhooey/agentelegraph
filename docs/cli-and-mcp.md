# CLI, MCP tools, and configuration

## Running and inspecting the broker

Start the broker with its shipped defaults (`127.0.0.1:7337`, `/mcp`, WAL-mode SQLite):

```bash
agentelegraph serve
```

Check broker health, single-message delivery/ack status, active sessions, and live peer activity from the terminal:

```bash
agentelegraph status
agentelegraph status --json
agentelegraph status --message <message_id>
agentelegraph status --message <message_id> --json
agentelegraph query
agentelegraph unread
agentelegraph query sessions --json
agentelegraph activity
agentelegraph activity --window-seconds 900 --waiting-only --limit 50 --json
```

Send, acknowledge, inspect history, wait for, or revoke messages directly from shell scripts or the terminal without invoking an LLM:

```bash
agentelegraph send <session_id> "Build is green"
agentelegraph send <session_id> "Run checks" --thread "Release" --idempotency-key release-42 --require-ack --ack-timeout-seconds 120
agentelegraph ack <message_id> started --note "Running integration suite"
agentelegraph messages --peer <session_id> --thread "Release" --since-id 10 --limit 25
agentelegraph wait --timeout 0
agentelegraph revoke <message_id>
```

Cancel parked `wait_for_message` listeners on demand while leaving pending messages intact in SQLite:

```bash
agentelegraph cancel-waiter <session_id>
agentelegraph cancel-waiter --all
agentelegraph cancel-waiter --all --json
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
| `GET /sessions` | Active registered sessions with live status (`listening`, `idle`, `stale`) and unread counts. |
| `POST /sessions/register` | Hook/wrapper session registration with optional `include_recent_messages`. |
| `GET /activity` | Strictly metadata-only active conversations and waiting requests (`window_seconds`, `waiting_only`, `limit`; zero message bodies). |
| `GET /messages` | Authenticated conversation history scoped to `from_session == caller` or `to_session == caller` (`peer`, `thread_id`, `since_id`, `limit`; requires `X-Agentelegraph-Session-Id` and `X-Agentelegraph-Session-Secret` headers). |
| `GET /messages/{id}` | Authenticated single-message delivery and acknowledgment status scoped to `from_session` or `to_session` (header auth required). |
| `POST /messages/{id}/status` | Recipient-only acknowledgment progress update (`accepted`, `started`, `finished`, `failed`, optional `note`). |
| `POST /messages/send` | Zero-LLM direct or `to_filter` send supporting `idempotency_key`, `require_ack`, `ack_timeout_seconds`, and `wait_reply_seconds`. |
| `POST /messages/wait` | Zero-LLM non-blocking drain or bounded/blocking wait for inbound messages. |
| `POST /messages/revoke` | Sender-only cancellation of an unread pending message. |
| `POST /waiters/cancel` | Release parked `wait_for_message` listeners for one session or `--all`. |

## MCP tools

- **`register`:** Registers or refreshes a session with `vendor`, `workspace`, optional `session_id` (auto-generated if omitted), optional `mode` (`listen`, `on-demand`, `send-only`), optional `description`, optional `supports_claude_channel`, optional `session_secret` (to re-bind across reconnects or claim a permanent `sessions.identities` entry), and optional `include_recent_messages` (capped at `50`); binds the calling Streamable HTTP MCP connection to that `session_id` and returns `session_secret`, `active_peers`, `unread_count`, and optional `recent_messages`.
- **`list_sessions`:** Lists active peer sessions within the TTL window with liveness timestamps, unread message counts, and optional glob/facet filters (`session_id`, `vendor`, `workspace`, `mode`, `status`, `exclude_self`, `exclude_sessions`).
- **`send_message`:** Persists a message to `to_session` (or multiple matching peers via `to_filter` with required `max_recipients` and optional `min_recipients`/`dry_run`), supports sender-scoped `idempotency_key` deduplication (single-recipient only), opt-in `require_ack` / `ack_timeout_seconds` crash-visible leases, and single-call synchronous replies via `wait_reply_seconds`, enforces additive `policy.grants` when configured, rejects sender spoofing, and immediately wakes any parked `wait_for_message` listener or Claude Code channel stream.
- **`wait_for_message`:** Returns pending messages immediately (`timeout_seconds: 0`) or blocks until messages arrive or `timeout_seconds` expires (`-1` or omitted waits indefinitely) for the connection's bound session (or an explicit `session_id` + `session_secret` on a secondary connection), atomically marking returned messages delivered (and re-queueing expired unacknowledged `require_ack` messages first when `messages.redeliver_on_ack_timeout` is enabled).
- **`revoke_message`:** Cancels an unread pending message by `message_id` while preserving the audit record in SQLite.
- **`ack_message`:** Reports recipient acknowledgment progress (`accepted`, `started`, `finished`, `failed`) with an optional `note` (`<= 500` UTF-8 bytes) for `message_id` without mutating delivery state.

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

- **`server`:** Configures `server.host` (loopback or private VPN IPv4/IPv6 address), `server.port`, and `server.mcp_path`; see [Networking](networking.md) for Tailscale and WireGuard topologies.
- **`sessions.identities`:** Declares permanent named bot identities backed by `secret_env` or `secret_file` (never inline plaintext), optional `description`, `allow_takeover` (default `true`), and `roles`.
- **`messages`:** Configures `default_ack_timeout_seconds` (default `60`), opt-in `redeliver_on_ack_timeout` (default `false`), and `max_delivery_attempts` (default `3`).
- **`policy`:** Configures additive, order-independent `policy.enforce` (default `false`) and `policy.grants` connecting `from` and `to` `role:<name>` or session-glob selectors with optional `broadcast: true`.

See [Multi-bot workflows](multi-bot-workflows.md) for complete YAML examples and recipes.

### Storage durability and permissions

The SQLite database runs in WAL mode with `PRAGMA foreign_keys = ON` and `PRAGMA synchronous = FULL` by default (`storage.synchronous: full`, configurable to `normal` for lower per-commit fsync latency).
The database directory and file are restricted to the owning user (`u=rwx,go=` and `u=rw,go=`) on Unix.

### Display customization

Message prefixes, emoji denoters, separators, header underlines, card framing (`display.frame_body`), and adaptive rule widths (`display.rule_max_width` capped at 120 columns when terminal width is known, and `display.rule_fallback_width` defaulting to 80 columns when unknown) are configurable under `display` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml`.
Framed message cards preserve sender newlines verbatim without manual hard wrapping so terminals and chat harnesses wrap paragraphs naturally.
