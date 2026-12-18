---
state: implemented
touches:
  - src/core/query/
  - src/core/filter.rs
  - src/core/model/
  - src/core/mod.rs
  - src/server/http.rs
---

# Uniform query model and selector predicates

## Observed state

`src/core/filter.rs` implements `glob_match`, `SessionFilter`, `SendTarget`, `resolve_send_target`, and `check_recipient_count_guard` exclusively for session discovery in `list_sessions` and recipient selection in `send_message`.
There is no typed `MessageFilter`, time-interval or age predicate, thread projection, summary aggregation type, or unified `Query` ADT in `src/core/`, and `DeliveryState` in `src/core/model/` does not derive `JsonSchema`.

## Desired state

- `src/core/query/` defines compact pure-`std` `Query` wire/API DTOs unifying all read operations across CLI, HTTP, MCP, and SQLite storage without any free-text DSL or duplicated in-memory relational engine (SQLite via `sea-query` + `sea-query-rusqlite`, using `SqliteStore::open_in_memory()` for fast in-memory tests, serves as the single query execution engine):
  - `QueryView`: `Sessions`, `Messages`, `Threads`, and `Summary`.
  - `SessionSelector`: `session_id` glob, `vendor: Vec<ClientVendor>`, `workspace` glob, `mode: Vec<RegisterMode>`, `status: Vec<RecipientStatus>`, `exclude_self: Option<bool>`, `exclude_sessions: Vec<String>`, `ttl_seconds: Option<u64>`, and `last_seen_within_seconds: Option<u64>`.
  - `MessageFilter`: `from_session` glob, `to_session` glob, `thread_id` glob, `state: Vec<DeliveryState>` (`pending`, `delivered`, `revoked`), `created_after_ms: Option<TimestampMs>`, `created_before_ms: Option<TimestampMs>`, `delivered_after_ms: Option<TimestampMs>`, `delivered_before_ms: Option<TimestampMs>`, `min_age_seconds: Option<u64>`, `max_age_seconds: Option<u64>`, `sender_status: Vec<RecipientStatus>`, `recipient_status: Vec<RecipientStatus>`, `ack_state: Vec<AckState>`, and `ack_expired: Option<bool>`.
  - `SummaryGroupBy`: `UnreadBySender`, `UnreadByRecipient`, `CountsByState`, and `CountsByVendor`.
  - `QuerySort`: `CreatedAsc`, `CreatedDesc`, `AgeDesc`, `SessionIdAsc`, and `LastSeenDesc`.
  - Result controls: `sort: Option<QuerySort>`, `limit: Option<usize>` (validated against a bounded maximum, default `100`), and `include_body: bool` (default `true` for `Messages`, ignored for `Sessions` and `Summary`).
- `QueryResponse` models typed results per view (`Sessions(Vec<SessionQueryRow>)`, `Messages(Vec<MessageQueryRow>)`, `Threads(Vec<ThreadSummaryRow>)`, `Summary(Vec<SummaryBucket>)`) where `SessionQueryRow` includes live `RecipientStatus` and `MessageQueryRow` optionally joins `sender_status` and `recipient_status` plus `age_seconds` and Plan `12` acknowledgment/lease metadata.
- `SendTarget` reuses `SessionSelector` directly alongside atomic `min_recipients`, `max_recipients`, and `dry_run` count guards (keeping `SessionFilter` as a backwards-compatible alias), with `SessionSelector::matches` / `matches_at` handling in-process send-target filtering.
- Pure validation (`Query::validate` and `MessageFilter::validate`) rejects contradictory time bounds (`created_after_ms > created_before_ms`, `delivered_after_ms > delivered_before_ms`), contradictory age bounds (`min_age_seconds > max_age_seconds`), invalid limits (`limit == 0` or `> MAX_QUERY_LIMIT`), and non-`Summary` `group_by` with typed `DomainError` variants mapped to HTTP `400 Bad Request`.

## Transition

- Derive `JsonSchema` on `DeliveryState`, `AckState`, and core IDs (`TimestampMs`, `SessionId`, `MessageId`, `IdempotencyKey`), and add typed query validation variants to `DomainError` in `src/core/model/` with HTTP `400` mappings in `src/server/http.rs`.
- Create `src/core/query/` implementing `Query`, `QueryView`, `SessionSelector`, `MessageFilter`, `SummaryGroupBy`, `QuerySort`, `QueryResponse`, pure validation, and the small `SessionSelector` matching predicate reusing `glob_match` without duplicating a relational query engine.
- Refactor `src/core/filter.rs` so `SendTarget::Filtered` embeds `SessionSelector` directly (with a `SessionFilter` alias) and re-export the unified types from `src/core/mod.rs`.
- Add focused unit tests covering `Query::validate`, wire JSON round-trips and `JsonSchema` generation, and `SessionSelector` matching with `SendTarget` count guards.
