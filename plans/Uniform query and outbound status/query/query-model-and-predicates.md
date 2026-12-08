---
state: proposed
touches:
  - src/core/query.rs
  - src/core/filter.rs
  - src/core/model.rs
  - src/core/mod.rs
observed-commit: 3f9764e
---

# Uniform query model and selector predicates

## Observed state

`src/core/filter.rs` implements `glob_match`, `SessionFilter`, `SendTarget`, `resolve_send_target`, and `check_recipient_count_guard` exclusively for session discovery in `list_sessions` and recipient selection in `send_message`.
There is no typed `MessageFilter`, time-interval or age predicate, thread projection, summary aggregation type, or unified `Query` ADT in `src/core/`, and `DeliveryState` in `src/core/model.rs` does not derive `JsonSchema`.

## Desired state

- `src/core/query.rs` defines a pure-`std` `Query` ADT unifying all read operations across CLI, HTTP, MCP, and storage without any free-text DSL:
  - `QueryView`: `Sessions`, `Messages`, `Threads`, and `Summary`.
  - `SessionSelector` (replacing `SessionFilter`): `session_id` glob, `vendor: Vec<ClientVendor>`, `workspace` glob, `mode: Vec<RegisterMode>`, `status: Vec<RecipientStatus>`, `exclude_self: Option<bool>`, `exclude_sessions: Vec<String>`, `ttl_seconds: Option<u64>`, and `last_seen_within_seconds: Option<u64>`.
  - `MessageFilter`: `from_session` glob, `to_session` glob, `thread_id` glob, `state: Vec<DeliveryState>` (`pending`, `delivered`, `revoked`), `created_after_ms: Option<TimestampMs>`, `created_before_ms: Option<TimestampMs>`, `delivered_after_ms: Option<TimestampMs>`, `delivered_before_ms: Option<TimestampMs>`, `min_age_seconds: Option<u64>`, `max_age_seconds: Option<u64>`, `sender_status: Vec<RecipientStatus>`, and `recipient_status: Vec<RecipientStatus>`.
  - `SummaryGroupBy`: `UnreadBySender`, `UnreadByRecipient`, `CountsByState`, and `CountsByVendor`.
  - `QuerySort`: `CreatedAsc`, `CreatedDesc`, `AgeDesc`, `SessionIdAsc`, and `LastSeenDesc`.
  - Result controls: `sort: Option<QuerySort>`, `limit: Option<usize>` (validated against a bounded maximum, default `100`), and `include_body: bool` (default `true` for `Messages`, ignored for `Sessions` and `Summary`).
- `QueryResponse` models typed results per view (`Sessions(Vec<SessionQueryRow>)`, `Messages(Vec<MessageQueryRow>)`, `Threads(Vec<ThreadSummaryRow>)`, `Summary(Vec<SummaryBucket>)`) where `SessionQueryRow` includes live `RecipientStatus` and `MessageQueryRow` optionally joins `sender_status` and `recipient_status` plus `age_seconds`.
- `SendTarget` reuses `SessionSelector` directly alongside atomic `min_recipients`, `max_recipients`, and `dry_run` count guards so query filtering and `send` targeting share one predicate evaluator and one validation path.
- Pure validation helpers reject contradictory time bounds (`created_after_ms > created_before_ms`, `min_age_seconds > max_age_seconds`, `limit == 0`) with typed `DomainError` variants, and all query evaluation functions are strictly read-only.

## Transition

- Add `JsonSchema` derive to `DeliveryState` and add typed query validation variants to `DomainError` in `src/core/model.rs`.
- Create `src/core/query.rs` implementing `Query`, `QueryView`, `SessionSelector`, `MessageFilter`, `SummaryGroupBy`, `QuerySort`, `QueryResponse`, and pure predicate/aggregation evaluators reusing `glob_match`.
- Refactor `src/core/filter.rs` (or fold its remaining `SendTarget` and count-guard helpers into `src/core/query.rs`) so `SendTarget::Filtered` embeds `SessionSelector` directly and re-export the unified types from `src/core/mod.rs`.
- Add comprehensive unit tests covering every facet combination, glob matching, time-interval and age bounds, summary groupings, contradictory-bound rejection, and `SendTarget` count guards.
