# Decisions — Unread awareness resolution and plugin hygiene

## Reuse and dependency verification

| Sub-capability | Tier | Pinned library / tool | Verified public API entry point |
| --- | --- | --- | --- |
| Event-driven bounded in-broker waiter handoff on `send` | 2 (Existing local unit over Tier 4 `tokio 1`) | `src/broker/hub.rs` (`WakeupHub`) + `tokio::sync::Notify` & `tokio::time::timeout` | `Notify::notified`, `Notified::enable`, `Notify::notify_waiters`, `tokio::time::timeout` |
| SQLite schema migration `0016` and partial index query | 2 (Existing local unit over Tier 4 `rusqlite 0.38` + `sea-query 1`) | `src/storage/sqlite/{migrations,messages,query/awareness}.rs` + `sea-query` / `rusqlite` | `MIGRATIONS` registry, `sea_query::Query::select`, `rusqlite::Connection::execute` |
| Pure awareness footer IR, duration formatting, and escaping | 2 (Existing local unit) | `src/core/display/{awareness,format}.rs` | `build_caller_awareness_footer`, `render_caller_awareness_footer`, `format_duration_seconds` |
| Dual-backend (`SqliteStore` vs. `InMemoryStore`) differential verification | 2 / 4 (Existing local harness over `proptest 1`) | `src/storage/contract_tests.rs` + `proptest` | `proptest::proptest!` differential oracle over `BrokerStore` |
| Antigravity plugin strict schema validation | 1 (Native / built-in) | Installed `agy` CLI (`agy plugin validate --strict`) | `agy plugin validate --strict plugins/antigravity` |

### Explicit compromise disclosures

- **Bounded 50 ms `Notify` handoff window on `send`:** `WakeupHub` wakes a parked `wait` task inside the same Tokio runtime, which normally completes `drain_unread` in `< 2 ms`.
  Bounding the wait at `50 ms` guarantees a cancelled, overloaded, or wedged waiter can never stall `send`, at the negligible cost that an unusually slow SQLite write during a spike still falls back cleanly to `state: "pending"` and immediate agent JSON visibility.
- **Zero new external crates:** Every sub-capability reuses already-pinned `tokio`, `rusqlite`, `sea-query`, `serde`, `proptest`, and `src/core/display/awareness.rs`.

## Separating agent JSON awareness from human terminal display

- **Decision:** Keep `caller_awareness.pending_outbound` in MCP/HTTP JSON unfiltered by `display.outbound_unread_min_age_seconds` while raising the shipped default `display.outbound_unread_min_age_seconds` from `0` to `30` (and suppressing the just-sent message in `send`'s rendered footer unless aged).
- **Drivers:** Agents need immediate machine-readable feedback when a sent message is not consumed (peer `idle`, `stale`, `on-demand`, or mid-turn), whereas humans watching a terminal should not see an alarming `⏳ Unread outbound (1) ... (listening, 0s ago, alert in 5m)` footer beneath every brand-new `📤 ❯❯❯` send confirmation.

### Alternatives Considered

- **Filter `caller_awareness.pending_outbound` JSON by `min_age_seconds` too:** Rejected because agents would lose immediate knowledge that a message was not consumed by an idle or mid-turn peer.
- **Keep `display.outbound_unread_min_age_seconds: 0` and rely only on in-broker handoff:** Rejected because messages sent to `on-demand` or mid-turn peers still sit `pending` at `0s ago`, and printing `⏳ Unread outbound` immediately on every `send` creates constant visual noise.

## Tracking strictly surfaced unread messages for resolution

- **Decision:** Persist `unread_surfaced_at` (migration `0016`) only when a pending outbound message is actually displayed as unread to the sender (either rendered into an `⏳ Unread outbound` footer past `min_age_seconds` or emitted as a fired `⏳ ❯` unread-timeout alert), and persist `unread_resolved_notified_at` the single time its `✅ Read` or `↩️ Revoked` resolution is surfaced in `caller_awareness`.
- **Drivers:** Guarantees every unread warning shown to the user closes cleanly once read or revoked without turning normal fast deliveries into noisy read receipts, and survives broker restarts via SQLite.

### Alternatives Considered

- **Track surfaced IDs only in broker RAM:** Rejected because a daemon reload (`mcp-proxy` zero-downtime restart) would lose surfaced state and leave pre-restart warnings unresolved in the user's scrollback.
- **Emit `✅ Read` for every delivered message:** Rejected because it doubles output clutter on healthy interactive exchanges where no unread warning was ever shown.

## Piggybacked versus active unread resolution delivery

- **Decision:** Deliver `resolved_outbound` strictly via piggybacked `caller_awareness` (attached once to the sender's next broker response or `wait` wakeup and rendered in the footer as `✅ Read: #<id> → <peer> (after <duration>)` or `↩️ Revoked: #<id> → <peer>`), incurring zero extra LLM turns across all harnesses, with no active idle-wakeup push (`messages.notify_on_alerted_read`) unless explicitly opted into in a future plan.
- **Drivers:** Closes every surfaced unread warning cleanly at zero token cost across all interactive harnesses without burning an extra LLM turn solely to acknowledge a read receipt.

### Alternatives Considered

- **Wake an idle sender immediately with a synthetic broker message whenever a surfaced unread is read:** Rejected as default because waking an idle `agy` or Claude Code session costs a full LLM turn solely to acknowledge a read receipt; piggybacking closes the loop at zero token cost (and programmatic UI toasts can surface it passively in a follow-on if desired).

## Antigravity plugin strict validation and logo

- **Decision:** Rename the top-level key in `plugins/antigravity/hooks.json` from `"hooks"` to `"agentelegraph"` (eliminating the `agy plugin validate --strict` hook-naming warning) and leave `plugins/antigravity/plugin.json` `"logo"` unset.
- **Drivers:** Antigravity parses top-level keys in `hooks.json` as named hook groups rather than a Claude-style `"hooks"` wrapper, while `"logo"` is purely cosmetic and optional under strict validation.

### Alternatives Considered

- **Keep `"hooks"` at the top level for symmetry with `plugins/claude/hooks/hooks.json`:** Rejected because Antigravity parses top-level keys as named hook groups, causing every handler to load under one hook literally named `"hooks"` and failing strict validation hygiene.
- **Bundle a `plugins/antigravity/assets/logo.svg` icon and `"logo"` field in `plugins/antigravity/plugin.json`:** Deferred as unnecessary for hook schema compliance; can be added independently later if a custom plugin icon is wanted.
