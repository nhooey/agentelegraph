---
state: implemented
touches:
  - config/defaults.yaml
  - src/config/model.rs
  - src/broker/hub.rs
  - src/broker/send.rs
  - src/broker/wait.rs
  - src/broker/tests/query.rs
  - src/server/mcp.rs
  - docs/cli-and-mcp.md
observed-commit: 45ec482
---

# In-broker send handoff and min-age default

## Observed state

`send` in `src/broker/send.rs` notifies a recipient's parked `wait` task asynchronously and immediately snapshots `SentMessageSummary` and `caller_awareness` before the in-process `wait` task drains the row, while `config/defaults.yaml` sets `display.outbound_unread_min_age_seconds: 0`, causing every `send` to a `listening` peer to print `⏳ Unread outbound (1) ... (listening, 0s ago, alert in 5m)`.

## Desired state

- `WakeupHub` (`src/broker/hub.rs`) exposes a per-session delivery handoff notifier triggered by `src/broker/wait.rs` (and synchronous reply drains in `src/broker/send.rs`) immediately after `drain_unread` commits `delivered`.
- When `send` (single-recipient and `to_filter`) wakes an active in-process waiter (`had_waiter || woke_reply`, non-deduplicated), it enables the handoff notifier before waking the waiter and awaits delivery with a strict `50 ms` timeout (`tokio::time::timeout`), refreshing the sent message's status (`state: "delivered"`) before computing `caller_awareness`.
- When a message is not immediately consumed (peer is `idle`, `stale`, `on-demand`, mid-turn, or handoff times out), `send` returns `state: "pending"` and immediately includes the message in structured `caller_awareness.pending_outbound` JSON so the agent is notified without delay.
- Shipped default `display.outbound_unread_min_age_seconds` in `config/defaults.yaml` and `src/config/model.rs` is `30` (documented in `docs/cli-and-mcp.md`), preventing `0s ago` `⏳ Unread outbound` footers from printing to the human terminal while preserving full configurability (including explicit `0` overrides).

### Check

- Broker and MCP tests verify `send` to a parked `wait` listener completes handoff in `< 50 ms`, returns `state: "delivered"`, and attaches zero `pending_outbound` for that message.
- Broker and display tests verify `send` to an `idle` peer returns `state: "pending"` with immediate `caller_awareness.pending_outbound` JSON and no rendered `⏳ Unread outbound` footer until `age_seconds >= 30` (or explicit `outbound_unread_min_age_seconds: 0`).
- `cargo test` and `cargo clippy --all-targets` pass cleanly (with existing tests that intentionally assert immediate footer rendering passing explicit `outbound_unread_min_age_seconds: 0`).

## Transition

1. Add a lightweight per-session `delivery_notify: Arc<Notify>` signal on `WakeupHub` (`src/broker/hub.rs`) and fire it right after `drain_unread` / `drain_matching_reply` commits `delivered` in `src/broker/wait.rs` and `src/broker/send.rs`.
2. In `src/broker/send.rs`, register and enable the handoff notifier before calling `hub.notify` / `hub.notify_reply_waiters`, await `tokio::time::timeout(Duration::from_millis(50), ...)` only when an active in-process waiter was woken, and refresh message state before computing `caller_awareness`.
3. Update `display.outbound_unread_min_age_seconds` from `0` to `30` in `config/defaults.yaml`, `src/config/model.rs`, and `docs/cli-and-mcp.md`, updating unit/integration tests that rely on immediate footer rendering to set `0` explicitly while adding dedicated handoff and default-30s tests.
