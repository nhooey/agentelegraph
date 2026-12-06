# Unread timeout alerts

This plan decomposes delayed "not-read" notifications into six orthogonal domain workstreams so senders receive a single durable alert when a peer message stays `pending` past its deadline without creating alert loops, bloating MCP tool schemas, or breaking `InMemoryStore` and `SqliteStore` parity.

## Domain boundaries

- **Configuration:** shipped broker defaults for `messages.default_unread_alert_after_seconds` (`300` seconds) and sweeper cadence, strict unknown-key coverage, and regenerated JSON Schema in YAML.
- **Protocol:** compact `notify_if_unread_after_seconds` parameter on `SendMessageParams` respecting the Antigravity CLI customization token budget, plus deadline metadata on `MessageRecord` and `SendMessageResponse`.
- **Storage:** SQLite migration `0004_unread_timeout_alerts.sql` adding nullable epoch-millisecond alert timestamps, a partial index for pending due alerts, persisted `register_mode` on `sessions`, and symmetric `InMemoryStore` and `SqliteStore` atomic claim operations.
- **Scheduler:** background sweeper in `BrokerService` wired into `serve` with graceful cancellation, at-most-once claim-and-notify over `WakeupHub` and `ChannelRegistry`, and strict anti-loop and `send-only` suppression invariants.
- **Display and status:** dedicated unread-timeout alert renderer in `src/core/display.rs` respecting the 80-column rule cap and preserved newlines, plus a pull-based `agentelegraph messages` status query with zero wakeups.
- **Docs:** concise guidance in `skills/agentelegraph/SKILL.md` and `README.md` covering default deadlines, `0` to disable alerts, and pull-based delivery status inspection.

```mermaid
flowchart LR
  config["Configuration (defaults and schema)"]
  protocol["Protocol (SendMessageParams and schema budget)"]
  storage["Storage (migration and atomic claim)"]
  scheduler["Scheduler (sweeper and anti-loop)"]
  display["Display and status (renderer and CLI query)"]
  docs["Docs (skill and README)"]

  config --> protocol
  config --> scheduler
  protocol --> storage
  storage --> scheduler
  storage --> display
  scheduler --> display
  protocol --> docs
  scheduler --> docs
  display --> docs
```
