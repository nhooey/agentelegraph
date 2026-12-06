---
state: proposed
needs:
  - send-and-schema-budget
  - sweeper-and-anti-loop
  - alert-rendering-and-status
touches:
  - skills/agentelegraph/SKILL.md
  - README.md
observed-commit: 9b70a60
---

# Skill and README guidance for unread alerts

## Observed state

`skills/agentelegraph/SKILL.md` documents send-time stale/idle recipient warnings and `revoke_message`, and `README.md` documents the five MCP tools and CLI subcommands, but neither mentions delayed unread-timeout alerts, `notify_if_unread_after_seconds`, or pull-based delivery status checks.

## Desired state

- `skills/agentelegraph/SKILL.md` briefly documents:
  - `send_message` defaults to a delayed unread alert after `300` seconds (configurable via `messages.default_unread_alert_after_seconds`), accepts `notify_if_unread_after_seconds: 0` for fire-and-forget messages, and never triggers alert loops.
  - When an unread-timeout alert arrives, the sender can inspect status, follow up, or call `revoke_message` if the message is still pending.
- `README.md` documents `notify_if_unread_after_seconds`, `messages.default_unread_alert_after_seconds`, and `agentelegraph messages` for pull-based delivery status inspection without bloating the tool prompt or skill budget.

## Transition

- Add concise unread-timeout alert bullets under the `Send messages` workflow section in `skills/agentelegraph/SKILL.md`.
- Update `README.md` configuration and CLI tables with `messages.default_unread_alert_after_seconds` and `agentelegraph messages`.
- Verify one-sentence-per-line Markdown hygiene on both modified files.
