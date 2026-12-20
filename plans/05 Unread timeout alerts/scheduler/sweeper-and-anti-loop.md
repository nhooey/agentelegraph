---
state: implemented
needs:
  - alert-defaults
  - durable-alert-state
touches:
  - src/broker/alerts.rs
  - src/broker/mod.rs
  - src/broker/tests/alerts.rs
  - src/broker/tests/mod.rs
  - src/cli/daemon/serve.rs
  - src/core/mod.rs
  - src/core/model/delivery.rs
  - src/core/model/mod.rs
  - src/server/http.rs
  - src/server/mod.rs
  - tests/integration/e2e_broker/delivery.rs
observed-commit: 4407cd4
---

# Background sweeper and anti-loop invariants

## Observed state

`BrokerService` (`src/broker/`) only wakes recipients synchronously inside `send`, and `src/server/http.rs` runs only the Axum HTTP server without a background deadline sweeper.
There is no mechanism to enqueue or deliver synthetic unread-timeout notifications back to `from_session` when a message stays `pending` past a deadline.

## Desired state

- `BrokerService` exposes a single-step `process_due_unread_alerts(&self, now: TimestampMs) -> Result<usize, BrokerError>` method and a supervised background sweeper task started alongside `serve` and stopped cleanly via `CancellationToken` on shutdown.
- Each sweeper tick atomically claims due messages via `claim_due_unread_alerts(now, batch_limit)` so every pending message fires at most once across concurrent ticks and broker restarts.
- Safety and anti-loop invariants hold unconditionally:
  - **No alert on alerts:** synthetic unread-timeout notifications are enqueued with `unread_alert_at: None` and tagged with metadata (`agentelegraph.kind = "unread_timeout_alert"`, `agentelegraph.original_message_id = "<id>"`), guaranteeing zero risk of infinite alert loops.
  - **Cancel on delivery or revoke:** messages that transitioned to `delivered` or `revoked` before the claim transaction are excluded by the storage predicate and never trigger an alert.
  - **Suppress inactive or `send-only` senders:** if `from_session` is unregistered, has exceeded `sessions.ttl_seconds` with no active listener, or registered with `RegisterMode::SendOnly` (persisted in `sessions.mode`), the claim still marks `unread_alert_sent_at` so it is never retried and no synthetic notification is enqueued.
- Eligible alerts enqueue a synthetic notification addressed to `from_session` (reporting `to_session`, `original_message_id`, elapsed wait duration, and live `RecipientStatus`) and notify `from_session` through the `WakeupHub::notify` and `PushChannelRegistry::push_message` delivery path.

## Transition

- Implement `BrokerService::process_due_unread_alerts` and `BrokerService::spawn_unread_alert_sweeper` in `src/broker/`, waking `from_session` via `WakeupHub` and `PushChannelRegistry`.
- Wire sweeper startup and graceful `CancellationToken` shutdown into `src/cli/daemon/serve.rs` (and `src/server/http.rs` test helpers where needed).
- Add unit and integration tests in `src/broker/tests/` using deterministic timestamps (`ManualClock`) verifying at-most-once delivery, restart durability, `delivered` and `revoked` suppression, `send-only` and expired-sender suppression, and non-recurrence of alerts on synthetic alert messages.
