---
state: implemented
needs:
  - durable-alert-state
  - sweeper-and-anti-loop
touches:
  - README.md
  - docs/cli-and-mcp.md
  - docs/multi-bot-workflows.md
  - skills/agentelegraph/SKILL.md
  - src/broker/tests/alerts.rs
  - src/broker/wait.rs
  - src/channels/mod.rs
  - src/cli/broker/wait.rs
  - src/core/display/alert.rs
  - src/core/display/awareness.rs
  - src/core/display/card.rs
  - src/core/display/format.rs
  - src/core/display/mod.rs
  - src/core/display/tests.rs
  - src/core/display/tool_card.rs
  - src/core/mod.rs
observed-commit: ed48fbc
---

# Alert card rendering and documentation

## Observed state

`src/core/display/` provides formatters for registration, inbound and outbound messages, revocations, session lists, send-time recipient warnings, and caller-awareness footers, but no dedicated formatter for delayed unread-timeout alert cards.
`skills/agentelegraph/SKILL.md`, `docs/cli-and-mcp.md`, and `README.md` do not document `notify_if_unread_after_seconds`, `messages.default_unread_alert_after_seconds`, or how unread-timeout deadlines surface in `query` and `caller_awareness`.

## Desired state

- `src/core/display/` provides a pure `format_unread_alert_with_style` formatter rendering delayed alerts cleanly in both Markdown and plain-text targets (for example `⏳ ❯ Unread after 5m: 🤖·<to_session>  🔖·<id> (still pending, <recipient_status>)`), using configured `DisplayFormat` tokens (`unread_alert_prefix`), honoring the 80-column fallback rule cap (`rule_fallback_width` / `rule_max_width`), and preserving newlines verbatim.
- `WaitOutcome::into_response` (`src/broker/`) and `PushChannelRegistry` (`src/channels/mod.rs`) detect synthetic unread-timeout alert records by metadata and render them with `format_unread_alert_with_style` instead of a generic peer-message header.
- Pull-based inspection of `unread_alert_at` and `unread_alert_sent_at` works directly through the uniform `query` surface (`POST /query`, MCP `query`, `agentelegraph query messages`, `agentelegraph messages`, `agentelegraph unread`) and `caller_awareness` countdowns (`docs/cli-and-mcp.md`) with zero duplicate HTTP or CLI endpoints.
- `skills/agentelegraph/SKILL.md`, `docs/cli-and-mcp.md`, and `README.md` concisely document:
  - `send` defaults to a delayed unread alert after `300` seconds (configurable via `messages.default_unread_alert_after_seconds`), accepts `notify_if_unread_after_seconds: 0` for fire-and-forget messages, and never triggers alert loops.
  - When an unread-timeout alert arrives, the sender can inspect status via `query` / `agentelegraph unread`, follow up, or call `revoke` if the message is still pending.

## Transition

- Add `format_unread_alert_with_style` and duration-formatting helpers (such as `300s` -> `5m`) in `src/core/display/`, reusing rule-width clamping and newline preservation.
- Route synthetic unread-timeout alert messages through `format_unread_alert_with_style` in `src/broker/` and `src/channels/mod.rs`.
- Add concise unread-timeout alert guidance to `skills/agentelegraph/SKILL.md`, `docs/cli-and-mcp.md`, and `README.md` covering `messages.default_unread_alert_after_seconds`, `messages.unread_alert_poll_interval_ms`, and `display.unread_alert_prefix`.
- Add snapshot and unit tests covering compact alert formatting, 80-column rule bounds, and alert-deadline rendering in `caller_awareness` footers, and verify one-sentence-per-line Markdown hygiene on modified docs.
