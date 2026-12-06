---
state: proposed
needs:
  - alert-defaults
  - send-and-schema-budget
  - durable-alert-state
  - sweeper-and-anti-loop
  - alert-rendering-and-status
  - skill-and-plan-docs
observed-commit: 9b70a60
---

# Unread timeout alerts

## Observed state

`send_message` in `src/broker/mod.rs` checks recipient liveness once at send time (`RecipientStatus`) and enqueues a `pending` row in SQLite (`src/storage/sqlite.rs`), but `agentelegraph` provides no delayed notification when a message goes unread.
`SendMessageParams` (`src/protocol/mcp.rs`) has no unread-alert timeout parameter, `messages` (`migrations/0003_revoked_state.sql`) has no alert deadline or sent-at columns, `sessions` does not persist `register_mode`, and `src/server/http.rs` runs no background sweeper task.
Senders also have no lightweight pull-based CLI or HTTP query to inspect whether a previously sent message is still `pending`, `delivered`, or `revoked`.

## Non-goals

- Push read-receipts on every successful `wait_for_message` delivery are out of scope because positive delivery echoes add extra agent turns and noise on every normal exchange.
- Repeated reminder nag loops or exponential backoff retries after the first unread alert are out of scope; each message triggers at most one alert.
- Changing the pluggable external storage backend protocol belongs to [Storage plugins](../Storage%20plugins/readme.md), though the new `BrokerStore` methods stay backend-agnostic so future storage plugins can adopt them cleanly.
- Auto-revoking unread messages when the timeout expires is out of scope; senders decide whether to call `revoke_message` or follow up after receiving an alert.

## Rabbit holes

- Do not allow synthetic unread-timeout alert notifications to schedule their own unread timeout alerts, or a pair of idle sessions will trigger an infinite self-sustaining alert loop.
- Do not bloat `SendMessageParams` doc comments or add verbose nested JSON Schema structures that push `agentelegraph` MCP tool definitions over Antigravity CLI's 20k-token customization budget.
- Do not rely solely on in-memory Tokio timers without persisting `unread_alert_at` and `unread_alert_sent_at` in storage, because broker restarts would silently drop pending deadlines or fire duplicate alerts.
- Do not fire alerts to `send-only` or expired sessions, which have no listener to receive them and would accumulate stale synthetic rows.

## Desired state

- `send_message` accepts an optional `notify_if_unread_after_seconds: Option<u64>` parameter where omitted (`None`) defaults to `messages.default_unread_alert_after_seconds` (`300` seconds in `config/defaults.yaml`), `Some(0)` disables the alert for fire-and-forget messages, and `Some(n)` (`n > 0`) schedules one alert if the message remains `pending` after `n` seconds.
- `SendMessageParams` keeps its field name and generated JSON Schema compact so MCP tool schema budgets remain well within Antigravity CLI limits.
- Alert deadlines (`unread_alert_at`) and one-shot claim timestamps (`unread_alert_sent_at`), along with session `register_mode`, persist durably in SQLite (`migrations/0004_unread_timeout_alerts.sql`) with a partial index for pending due alerts and full behavioral parity in `InMemoryStore`.
- A supervised background sweeper in `BrokerService` atomically claims due alerts at most once across concurrent ticks and broker restarts, notifies `from_session` via the existing `WakeupHub` and `ChannelRegistry` delivery path, suppresses alerts for delivered, revoked, `send-only`, or inactive senders, and never schedules an unread alert on a synthetic alert notification itself.
- `src/core/display.rs` renders unread timeout alerts with a dedicated compact formatter respecting the 80-column rule cap and preserved newlines, and `agentelegraph messages` exposes pull-based delivery status (`delivery_state` and `delivered_at`) with zero wakeups.
- `skills/agentelegraph/SKILL.md` and `README.md` document the default timeout, `0` opt-out, alert behavior, and pull-based status check.

### Check

- `agentelegraph config show --defaults` and `agentelegraph config schema` include `messages.default_unread_alert_after_seconds: 300` with schema parity tests passing.
- `cargo test` passes unit, integration, and restart-recovery tests covering `InMemoryStore` and `SqliteStore` parity, at-most-once claims, anti-loop suppression, `delivered` and `revoked` cancellation, `send-only` suppression, and compact alert rendering.
- `agentelegraph messages` reports message `delivery_state` and `delivered_at` without triggering any `WakeupHub` or `ChannelRegistry` notification.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Nix module evaluation checks.
