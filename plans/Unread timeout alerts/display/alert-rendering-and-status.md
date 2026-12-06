---
state: proposed
needs:
  - durable-alert-state
  - sweeper-and-anti-loop
touches:
  - src/core/display.rs
  - src/protocol/http.rs
  - src/server/http.rs
  - src/cli/mod.rs
  - src/cli/messages.rs
observed-commit: 9b70a60
---

# Alert rendering and pull-based status query

## Observed state

`src/core/display.rs` provides formatters for registration, inbound and outbound messages, revocations, session lists, and send-time recipient warnings, but no formatter for delayed unread-timeout alerts.
`src/server/http.rs` mounts `/healthz`, `/sessions`, and `/waiters/cancel`, and `src/cli/mod.rs` provides `sessions` and `status`, with no pull-based command to inspect a sent message's `delivery_state` and `delivered_at`.

## Desired state

- `src/core/display.rs` provides a pure `format_unread_alert_with_style` formatter rendering delayed alerts cleanly in both Markdown and plain-text targets (for example `⏳ ❯ Unread after 5m: 🤖·<to_session>  🔖·<id> (still pending, <recipient_status>)`), using configured `DisplayFormat` tokens, honoring the 80-column fallback rule cap (`rule_fallback_width` / `rule_max_width`), and preserving newlines verbatim.
- `WaitOutcome::into_response` and `ChannelRegistry` detect synthetic unread-timeout alert records by metadata and render them with `format_unread_alert_with_style` instead of a generic peer-message header.
- A lightweight pull-based status query is available via `GET /messages` (filtered by `id` or `from_session`) and `agentelegraph messages [--id <id> | --from <session_id>] [--json]` reading existing `delivery_state`, `created_at`, `delivered_at`, `revoked_at`, and `unread_alert_at` fields with zero `WakeupHub` or `ChannelRegistry` side effects.

## Transition

- Add `format_unread_alert_with_style` and duration-formatting helpers (such as `300s` -> `5m`) in `src/core/display.rs`, reusing existing rule-width clamping and newline preservation.
- Route synthetic unread-timeout alert messages through `format_unread_alert_with_style` in `src/broker/mod.rs` and `src/channels/mod.rs`.
- Add `MessageStatusDto` and `MessagesResponse` in `src/protocol/http.rs`, mount `GET /messages` in `src/server/http.rs`, and add `src/cli/messages.rs` wired into `src/cli/mod.rs`.
- Add snapshot and unit tests covering compact alert formatting, 80-column rule bounds, and zero-wakeup `GET /messages` status queries.
