# CLI, MCP tools, and configuration

## Running and inspecting the broker

Start the broker with its shipped defaults (`127.0.0.1:7337`, `/mcp`, WAL-mode SQLite):

```bash
agentelegraph serve
```

Check broker health, pending message counts, and active sessions from the terminal:

```bash
agentelegraph status
agentelegraph status --json
agentelegraph sessions
agentelegraph list
agentelegraph sessions --json
```

Send, wait for, or revoke messages directly from shell scripts or the terminal without invoking an LLM:

```bash
agentelegraph send <session_id> "Build is green"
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

## MCP tools

- **`register`:** Registers or refreshes a session with `vendor`, `workspace`, optional `session_id` (auto-generated if omitted), optional `description`, optional `supports_claude_channel`, and optional `session_secret` (to re-bind across reconnects); binds the calling Streamable HTTP MCP connection to that `session_id` and returns `session_secret`, `active_peers`, and `unread_count`.
- **`list_sessions`:** Lists active peer sessions within the TTL window with liveness timestamps, unread message counts, and optional glob/facet filters (`session_id`, `vendor`, `workspace`, `mode`, `status`, `exclude_self`, `exclude_sessions`).
- **`send_message`:** Persists a message to `to_session` (or multiple matching peers via `to_filter` with required `max_recipients` and optional `min_recipients`/`dry_run`), supports single-call synchronous replies via `wait_reply_seconds`, rejects sender spoofing, and immediately wakes any parked `wait_for_message` listener or Claude Code channel stream.
- **`wait_for_message`:** Returns pending messages immediately (`timeout_seconds: 0`) or blocks until messages arrive or `timeout_seconds` expires (`-1` or omitted waits indefinitely) for the connection's bound session (or an explicit `session_id` + `session_secret` on a secondary connection), atomically marking returned messages delivered.
- **`revoke_message`:** Cancels an unread pending message by `message_id` while preserving the audit record in SQLite.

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
2. Sparse user overrides (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`).
3. Environment variables (`AGENTELEGRAPH__<SECTION>__<KEY>`).
4. CLI flags (`--host`, `--port`, `--mcp-path`, `--db-path`, `--ttl-seconds`, `--log-level`).

The auto-generated JSON Schema serialized in YAML (`config/schema.yaml`, also printed by `agentelegraph config schema`) enables live editor autocomplete, hover docs, and validation via `yaml-language-server`.

### Storage durability and permissions

The SQLite database runs in WAL mode with `PRAGMA foreign_keys = ON` and `PRAGMA synchronous = FULL` by default (`storage.synchronous: full`, configurable to `normal` for lower per-commit fsync latency).
The database directory and file are restricted to the owning user (`u=rwx,go=` and `u=rw,go=`) on Unix.

### Display customization

Message prefixes, emoji denoters, separators, header underlines, card framing (`display.frame_body`), and adaptive rule widths (`display.rule_max_width` capped at 120 columns when terminal width is known, and `display.rule_fallback_width` defaulting to 80 columns when unknown) are configurable under `display` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml`.
Framed message cards preserve sender newlines verbatim without manual hard wrapping so terminals and chat harnesses wrap paragraphs naturally.
