---
state: proposed
needs:
  - query-model-and-predicates
touches:
  - src/core/model/
  - src/core/query.rs
  - src/core/display/
  - src/config/
  - config/defaults.yaml
  - config/schema.yaml
observed-commit: 9c9f6b6
---

# Command envelope, caller awareness, and display config

## Observed state

Each MCP command in `src/protocol/mcp.rs` returns an independent response struct (`RegisterResponse`, `ListSessionsResponse`, `SendMessageResponse`, `RevokeMessageResponse`, `WaitForMessageResponse`) with no shared envelope or piggybacked caller awareness fields.
`config/defaults.yaml` and `src/config/` (`DisplayConfig`, validated via `cli-plugin-config` + `#[serde(deny_unknown_fields)]`) configure message headers, prefixes, programmatic rendering, and rule widths, but have no settings controlling piggybacked outbound-unread or inbound-unread footers, and `src/core/display/` has no awareness footer renderer.

## Desired state

- `src/core/query.rs` (or `src/core/model/`) defines:
  - `PendingOutboundSummary`: `message_id: MessageId`, `to_session: SessionId`, `thread_id: Option<String>`, `age_seconds: u64`, `recipient_status: RecipientStatus`, and `unread_alert_in_seconds: Option<u64>` (populated when [Unread timeout alerts](../../05%20Unread%20timeout%20alerts/_0-overview.md) deadlines are present).
  - `CallerAwareness`: `pending_outbound: Vec<PendingOutboundSummary>`, `pending_outbound_total: usize`, and `pending_inbound_count: usize`, with `is_empty()` returning `true` when both `pending_outbound_total == 0` and `pending_inbound_count == 0`.
  - `CommandEnvelope<T>`: generic response wrapper flattening `#[serde(flatten)] pub data: T` alongside `#[serde(default, skip_serializing_if = "Option::is_none")] pub caller_awareness: Option<CallerAwareness>`, ensuring zero payload noise when awareness is empty or disabled.
- `config/defaults.yaml`, `config/schema.yaml`, and `src/config/` (`DisplayConfig` / `DisplayFormat` + `validate.rs`) add four validated settings:
  - `display.outbound_unread_footer: true`
  - `display.outbound_unread_min_age_seconds: 0`
  - `display.outbound_unread_max_items: 5` (must be `>= 1`)
  - `display.inbound_unread_footer: true`
- `src/core/display/` provides a pure `format_caller_awareness_footer` formatter that renders a single compact, non-intrusive footer line appended below `rendered` when non-empty (for example `⏳ Unread outbound (2): #225 → peer-a: research (idle, 42s ago) · #228 → peer-b (listening, 5s ago)` and, when `pending_inbound_count > 0`, `📬 1 unread inbound waiting`), plus an `append_awareness_footer` helper that leaves `rendered` untouched when `CallerAwareness::is_empty()`.

## Transition

- Define `PendingOutboundSummary`, `CallerAwareness`, and `CommandEnvelope<T>` in `src/core/query.rs` and re-export them from `src/core/mod.rs`.
- Add `outbound_unread_footer`, `outbound_unread_min_age_seconds`, `outbound_unread_max_items`, and `inbound_unread_footer` to `DisplayFormat` (`DisplayConfig`), `src/config/validate.rs`, and `config/defaults.yaml`, and regenerate `config/schema.yaml`.
- Implement `format_caller_awareness_footer` and `append_awareness_footer` in `src/core/display/` using duration formatting and `rule_max_width` / `rule_fallback_width` conventions.
- Add unit tests covering `CommandEnvelope` serialization (`caller_awareness` omitted when `None`), config defaults and schema parity, truncation counts (`+N more`), alert countdown rendering, and empty-awareness no-op behavior.
