---
state: implemented
needs:
  - go-module-nix-build-and-pure-domain-core
touches:
  - internal/core/query/
  - internal/core/alerts/
  - internal/core/display/
  - internal/core/harness/
observed-commit: a30e16b
---

# Pure query engine awareness alerts and display IR

## Observed state

`src/core/query/`, `src/core/alerts.rs`, `src/core/display/` (with snapshots under `src/core/display/snapshots/`), and `src/core/harness/` implement uniform read queries, `caller_awareness`, synthetic broker alerts, Display IR cards/tables, and the five-harness adapter registry exclusively in Rust.

## Desired state

- `internal/core/query/` implements pure non-destructive `Query` evaluation (`sessions`, `messages`, `threads`, `summary`), `caller_awareness` (including `queued_for_peer`, `outbound_unread_min_age_seconds`, `outbound_unread_max_items`, and one-time closed-loop `resolved_outbound` summaries), and `CommandEnvelope` flattening with deterministic ordering.
- `internal/core/alerts/` implements pure `_broker` synthetic alert construction and classification (`unread_timeout_alert`, `ack_expiry_alert`), rejecting forged non-system senders or reserved `agentelegraph.*` metadata.
- `internal/core/display/` separates pure `DisplayIR` construction (`DisplayCard`, `SessionsTable`, `DisplayView`) from humble renderers (`RenderMarkdown`, `RenderTerminal`, `RenderPlain`), preserving rounded box cards (`╭─╮`, `├─┤`, `╰─╯`), ANSI-free plain output, and Unicode grapheme width/wrapping via `github.com/rivo/uniseg` (`v0.4.7`).
- `internal/core/harness/` provides the data-driven five-harness adapter table (`antigravity`, `claude`, `codex`, `grok`, `opencode`) covering programmatic render policies, `PreToolUse` hook schemas, and launch metadata.

### Check

- Semantic unit tests assert all filtering, grouping, sorting, awareness, alert, and truncation decisions directly on pure `QueryResponse` and `DisplayIR` structs with zero regex-scraped string assertions.
- Humble renderer golden tests compare Go `RenderMarkdown`, `RenderTerminal`, and `RenderPlain` output against Rust `src/core/display/snapshots/` fixtures and verify Unicode width clamping across `rule_fallback_width` and `rule_max_width`.

## Transition

1. Port `Query`, `SessionSelector`, `MessageFilter`, `CallerAwareness`, and `ActivitySnapshot` evaluation into `internal/core/query/`.
2. Port `_broker` synthetic alert builders and reserved-metadata guards into `internal/core/alerts/` and the data-driven harness adapter table into `internal/core/harness/`.
3. Port `DisplayIR` builders and humble Markdown/Terminal/Plain renderers into `internal/core/display/` using `github.com/rivo/uniseg`, verifying byte-for-byte parity on curated snapshots from `src/core/display/snapshots/`.
