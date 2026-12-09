---
state: proposed
needs:
  - 03 Uniform query and outbound status/goal
  - alert-defaults
  - send-and-schema-budget
  - durable-alert-state
  - sweeper-and-anti-loop
  - alert-rendering-and-docs
observed-commit: 61fc760
---

# Unread timeout alerts

## Observed state

`send_message` in `src/broker/send.rs` checks recipient liveness once at send time (`RecipientStatus`) and enqueues a `pending` row in SQLite (`src/storage/sqlite/`), but `agentelegraph` provides no delayed notification when a message goes unread.
`SendMessageParams` (`src/protocol/mcp.rs`) has no unread-alert timeout parameter, `messages` (`migrations/0003_revoked_state.sql`) has no alert deadline or sent-at columns, and `src/server/http.rs` runs no background sweeper task.
Session modes (`listen`, `on-demand`, `send-only`) already persist in `sessions.mode` via `migrations/0004_session_mode.sql`, and pull-based message status inspection belongs to [Uniform query and outbound status](../03%20Uniform%20query%20and%20outbound%20status/_0-overview.md).

## Non-goals

- Push read-receipts on every successful `wait` delivery are out of scope because positive delivery echoes add extra agent turns and noise on every normal exchange.
- Repeated reminder nag loops or exponential backoff retries after the first unread alert are out of scope; each message triggers at most one alert.
- Pull-based message and delivery-status queries (`POST /query`, `agentelegraph query`, `agentelegraph messages`, `agentelegraph unread`) belong to [Uniform query and outbound status](../03%20Uniform%20query%20and%20outbound%20status/_0-overview.md); this plan surfaces `unread_alert_at` and `unread_alert_sent_at` through those uniform query rows and `caller_awareness` countdowns instead of adding a duplicate endpoint.
- External storage plugin wire framing and supervision belong to [Storage plugins](../07%20Storage%20plugins/_0-overview.md), which builds on top of this plan's final `BrokerStore` surface including `claim_due_unread_alerts`.
- Auto-revoking unread messages when the timeout expires is out of scope; senders decide whether to call `revoke` or follow up after receiving an alert.
- Exhaustive state-space model checking (`stateright`) and virtual-clock Deterministic Simulation Testing for multi-hour alert sweeps belong to [08 Long-tail verification and formal methods](../08%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md).

## Rabbit holes

> [!WARNING]
> Do not allow synthetic unread-timeout alert notifications to schedule their own unread timeout alerts, or a pair of idle sessions will trigger an infinite self-sustaining alert loop.

- Do not bloat `send` tool doc comments or add verbose nested JSON Schema structures that push the five-tool MCP catalog over the `4,500`-byte cap or Antigravity CLI's 20k-token customization budget.
- Do not rely solely on in-memory Tokio timers without persisting `unread_alert_at_ms` and `unread_alert_sent_at_ms` in storage, because broker restarts would silently drop pending deadlines or fire duplicate alerts.
- Do not fire alerts to `send-only` or expired sessions, which have no listener to receive them and would accumulate stale synthetic rows.

## Architecture and domain split

This plan builds directly on [Uniform query and outbound status](../03%20Uniform%20query%20and%20outbound%20status/_0-overview.md) and decomposes delayed "not-read" notifications into five focused leaves:

- **Configuration:** shipped broker defaults for `messages.default_unread_alert_after_seconds` (`300` seconds), sweeper cadence, and `display.unread_alert_prefix`, with strict unknown-key coverage and regenerated `config/schema.yaml`.
- **Protocol:** compact `notify_if_unread_after_seconds` parameter on the consolidated five-tool MCP `send` schema, plus `unread_alert_at` and `unread_alert_sent_at` fields on `MessageRecord`, `MessageQueryRow`, and `PendingOutboundSummary.unread_alert_in_seconds`.
- **Storage:** SQLite migration `migrations/0007_unread_timeout_alerts.sql` adding nullable epoch-millisecond alert timestamps and a partial index for pending due alerts (reusing already-persisted `sessions.mode` from `migrations/0004_session_mode.sql`), plus symmetric `InMemoryStore` and `SqliteStore` atomic `claim_due_unread_alerts` operations.
- **Scheduler:** background sweeper in `BrokerService` wired into `serve` with graceful `CancellationToken` shutdown, at-most-once claim-and-notify over `WakeupHub` and `ChannelRegistry`, strict anti-loop and `send-only` suppression invariants, and debug/runtime invariant assertions on `BrokerService` state transitions (asserting synthetic alert notifications never carry `unread_alert_at`, claimed alerts never fire twice, and `send-only` sessions never receive alert deliveries).
- **Display and docs:** dedicated unread-timeout alert card formatter in `src/core/display/` respecting the 80-column rule cap and preserved newlines, plus concise guidance in `skills/agentelegraph/SKILL.md` and `README.md`.

```mermaid
flowchart LR
  upstream["Uniform query and outbound status"]
  config["Configuration (defaults and schema)"]
  protocol["Protocol (send param and alert fields)"]
  storage["Storage (0007 migration and atomic claim)"]
  scheduler["Scheduler (sweeper and anti-loop)"]
  display["Display and docs (alert card and guides)"]

  upstream --> config
  config --> protocol
  config --> scheduler
  protocol --> storage
  storage --> scheduler
  storage --> display
  scheduler --> display
```

## Desired state

- The consolidated MCP `send` tool accepts an optional `notify_if_unread_after_seconds: Option<u64>` parameter where omitted (`None`) defaults to `messages.default_unread_alert_after_seconds` (`300` seconds in `config/defaults.yaml`), `Some(0)` disables the alert for fire-and-forget messages, and `Some(n)` (`n > 0`) schedules one alert if the message remains `pending` after `n` seconds.
- `send` keeps its field name and generated JSON Schema compact so the five-tool MCP catalog stays at or below `4,500` bytes within Antigravity CLI limits.
- Alert deadlines (`unread_alert_at_ms`) and one-shot claim timestamps (`unread_alert_sent_at_ms`) persist durably in SQLite (`migrations/0007_unread_timeout_alerts.sql`) with a partial index for pending due alerts, full behavioral parity in `InMemoryStore`, and direct projection into uniform `query` rows and `caller_awareness` countdowns.
- A supervised background sweeper in `BrokerService` atomically claims due alerts at most once across concurrent ticks and broker restarts, notifies `from_session` via the existing `WakeupHub` and `ChannelRegistry` delivery path, suppresses alerts for delivered, revoked, `send-only` (using persisted `sessions.mode`), or inactive senders, and never schedules an unread alert on a synthetic alert notification itself.
- `src/core/display/` renders unread timeout alerts with a dedicated compact formatter respecting the 80-column rule cap and preserved newlines, and `skills/agentelegraph/SKILL.md` and `README.md` document the default timeout, `0` opt-out, alert behavior, and uniform `query` inspection.

### Check

- `agentelegraph config show --defaults` and `agentelegraph config schema` include `messages.default_unread_alert_after_seconds: 300`, `messages.unread_alert_poll_interval_ms: 1000`, and `display.unread_alert_prefix` with schema parity tests passing.
- `cargo test` passes unit, integration, and restart-recovery tests covering `InMemoryStore` and `SqliteStore` parity, at-most-once claims, anti-loop suppression, `delivered` and `revoked` cancellation, `send-only` suppression, compact alert rendering, and MCP schema budget (`<= 4,500 B`).
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Nix module evaluation checks.
