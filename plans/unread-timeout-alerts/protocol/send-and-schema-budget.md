---
state: proposed
needs:
  - alert-defaults
touches:
  - src/protocol/mcp.rs
  - src/core/model.rs
observed-commit: 9b70a60
---

# Send parameter and MCP schema budget

## Observed state

`SendMessageParams` in `src/protocol/mcp.rs` accepts `from_session`, `to_session`, `body`, `thread_id`, `metadata`, and `session_secret`, with no unread-alert timeout parameter.
`SendMessageInput` and `MessageRecord` in `src/core/model.rs` carry no `unread_alert_at` or `unread_alert_sent_at` fields, and `tool_definitions` emits the full `schemars::schema_for!(SendMessageParams)` output directly into MCP tool registration.

## Desired state

- `SendMessageParams` exposes an optional `notify_if_unread_after_seconds: Option<u64>` field with `#[serde(default)]` and exact three-way semantics:
  - `None` (omitted): falls back to `messages.default_unread_alert_after_seconds` (default `300` seconds).
  - `Some(0)`: explicitly disables the unread timeout alert for fire-and-forget messages.
  - `Some(n)` (`n > 0`): schedules a single unread alert at `now.saturating_add_secs(n)`.
- `SendMessageParams` keeps its field description and generated JSON Schema compact, aligned with the schema compaction work in PR #39 so Antigravity CLI's 20k-token customization budget never evicts `send_message`.
- `SendMessageInput` carries `unread_alert_at: Option<TimestampMs>`, and `MessageRecord` exposes `unread_alert_at: Option<TimestampMs>` and `unread_alert_sent_at: Option<TimestampMs>` with `#[serde(default, skip_serializing_if = "Option::is_none")]` so existing JSON consumers remain backward-compatible.

## Transition

- Add `notify_if_unread_after_seconds: Option<u64>` with a concise one-line doc comment to `SendMessageParams` in `src/protocol/mcp.rs`.
- Add `unread_alert_at` to `SendMessageInput` and `unread_alert_at` plus `unread_alert_sent_at` to `MessageRecord` in `src/core/model.rs`.
- Add a pure helper resolving `Option<u64>` plus broker default seconds and `now: TimestampMs` into `Option<TimestampMs>`, alongside unit tests covering `None`, `Some(0)`, `Some(n)`, and compact schema size assertions.
