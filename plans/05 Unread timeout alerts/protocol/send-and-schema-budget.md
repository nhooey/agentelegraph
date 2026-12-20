---
state: implemented
needs:
  - alert-defaults
touches:
  - src/broker/query.rs
  - src/broker/send.rs
  - src/cli/broker/send.rs
  - src/cli/mod.rs
  - src/core/model/
  - src/core/query/
  - src/protocol/mcp.rs
  - src/protocol/snapshots/agentelegraph__protocol__mcp__tests__mcp_tool_catalog.snap
observed-commit: b03fc57
---

# Send parameter, alert fields, and MCP schema budget

## Observed state

`SendMessageParams` in `src/protocol/mcp.rs` has no unread-alert timeout parameter, and `SendMessageInput` and `MessageRecord` in `src/core/model/` carry no `unread_alert_at` or `unread_alert_sent_at` fields.
`PendingOutboundSummary.unread_alert_in_seconds` and `MessageQueryRow` from [Uniform query and outbound status](../../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) have no persisted alert timestamps to surface yet.

## Desired state

- The consolidated MCP `send` schema (`SendParams` in `src/protocol/mcp.rs`) exposes an optional `notify_if_unread_after_seconds: Option<u64>` field with `#[serde(default)]` and exact three-way semantics:
  - `None` (omitted): falls back to `messages.default_unread_alert_after_seconds` (default `300` seconds).
  - `Some(0)`: explicitly disables the unread timeout alert for fire-and-forget messages.
  - `Some(n)` (`n > 0`): schedules a single unread alert at `now.saturating_add_secs(n)`.
- The `send` schema keeps its field description and flat Draft 2020-12 JSON Schema compact so the full consolidated six-tool MCP catalog (including `ack`) stays at or below `4,500` bytes and Antigravity CLI's 20k-token customization budget never evicts `agentelegraph` tools.
- `SendMessageInput` carries `unread_alert_at: Option<TimestampMs>`, and `MessageRecord` and `MessageQueryRow` expose `unread_alert_at: Option<TimestampMs>` and `unread_alert_sent_at: Option<TimestampMs>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`, while `PendingOutboundSummary.unread_alert_in_seconds` computes the remaining countdown when an alert deadline is pending.

## Transition

- Add `notify_if_unread_after_seconds: Option<u64>` with a concise one-line description to the consolidated `send` tool parameters in `src/protocol/mcp.rs`.
- Add `unread_alert_at` to `SendMessageInput`, add `unread_alert_at` and `unread_alert_sent_at` to `MessageRecord` (`src/core/model/`) and `MessageQueryRow` (`src/core/query.rs`), and populate `PendingOutboundSummary.unread_alert_in_seconds`.
- Add a pure helper resolving `Option<u64>` plus broker default seconds and `now: TimestampMs` into `Option<TimestampMs>`, alongside unit tests covering `None`, `Some(0)`, `Some(n)`, countdown calculation, and compact schema size assertions (`<= 4,500 B`).
