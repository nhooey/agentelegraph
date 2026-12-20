---
state: implemented
touches:
  - migrations/0013_session_metadata.sql
  - src/core/mod.rs
  - src/core/model/mod.rs
  - src/core/model/session.rs
  - src/core/model/tests.rs
  - src/core/query/mod.rs
  - src/core/query/tests.rs
  - src/core/state.rs
  - src/core/state/tests.rs
  - src/core/filter.rs
  - src/core/display/tests.rs
  - src/storage/contract_tests.rs
  - src/storage/sqlite/migrations.rs
  - src/storage/sqlite/sessions.rs
  - src/storage/sqlite/tests.rs
  - src/storage/sqlite/query/schema.rs
  - src/storage/sqlite/query/sessions.rs
  - src/storage/sqlite/query_tests.rs
  - src/server/http.rs
  - src/broker/register.rs
  - src/broker/send.rs
  - src/broker/tests/register.rs
  - src/cli/broker/query.rs
  - src/protocol/http.rs
  - src/protocol/mcp.rs
  - tests/integration/store_differential/ops.rs
  - tests/integration/store_differential/oracle.rs
---

# Session metadata schema and storage parity

## Observed state

`SessionRecord`, `PeerSummary`, and `RegisterInput` in `src/core/model/session.rs` carry only `session_id`, `vendor`, `workspace`, `description`, `supports_claude_channel`, `mode`, `registered_at`, `last_seen_at`, and `exited_at`.
The SQLite `sessions` table (last migrated in `migrations/0006_session_exited_at.sql`) has no `conversation_id` or `metadata_json` column, and `SessionFilter` in `src/core/filter.rs` cannot filter peers by `conversation_id`.

## Desired state

- **Domain types:** `SessionRecord`, `PeerSummary`, and `RegisterInput` include:
  - `conversation_id: Option<String>` (`skip_serializing_if = "Option::is_none"` on wire structs), normalized by trimming whitespace and treating empty strings as `None`.
  - `metadata: BTreeMap<String, String>` (`default`, `skip_serializing_if = "BTreeMap::is_empty"` on wire structs) for extensible local peer attributes (for example, `transcript_path`, `cmux_pane`, or harness-specific identifiers).
- **Validation bounds:** pure validation in `src/core/model/session.rs` enforces safety and size limits before persistence:
  - `conversation_id` rejects ASCII control characters and values exceeding `256` bytes with a typed `DomainError` variant.
  - `metadata` rejects more than `16` entries, blank or control-character keys, keys exceeding `64` bytes, or values exceeding `512` bytes, preventing payload bloat in `list_sessions` and `register` responses.
- **Reconnect preservation:** refreshing an existing session (`RegistrationDecision::RefreshExisting`) updates `conversation_id` and merges or replaces `metadata` when explicitly supplied, and preserves previously stored `conversation_id` and `metadata` when omitted so reconnects from environments without hook injection do not wipe peer identity.
  Reclaiming an expired or exited session (`RegistrationDecision::ReclaimExpired`) resets `conversation_id` and `metadata` to the new registration's values.
- **SQLite migration and parity:** additive SQLite migration `migrations/0013_session_metadata.sql` (version `13`, strictly after landed `0007`–`0011` and Plan `05`'s `0012`) adds nullable `conversation_id TEXT` and `metadata_json TEXT NOT NULL DEFAULT '{}'` columns to `sessions` plus `CREATE INDEX IF NOT EXISTS idx_sessions_conversation_id ON sessions(conversation_id) WHERE conversation_id IS NOT NULL`.
  `SqliteStore` and `InMemoryStore` persist, preserve, reclaim, and return `conversation_id` and `metadata` identically (verified by the shared `src/storage/contract_tests.rs` harness).
- **Filter predicate:** `SessionFilter` in `src/core/filter.rs` adds optional `conversation_id: Option<String>` (supporting exact or glob matching via `glob_match`) so callers can look up a peer directly by harness conversation ID.

## Transition

- Add `conversation_id` and `metadata` fields plus pure normalization and size/character validation helpers to `SessionRecord`, `PeerSummary`, and `RegisterInput` in `src/core/model/session.rs`, with typed `DomainError` variants in `src/core/model/mod.rs`.
- Add `conversation_id: Option<String>` to `SessionFilter` and its matcher in `src/core/filter.rs`.
- Add `migrations/0013_session_metadata.sql` and register it in `src/storage/sqlite/migrations.rs`.
- Update `RawSessionRow`, `decode_session_record`, `register_session_sql`, `get_session_sql`, and `list_sessions_sql` in `src/storage/sqlite/sessions.rs` plus `InMemoryStore` in `src/storage/mod.rs` to persist, preserve on refresh, reset on reclaim, and return `conversation_id` and `metadata`.
- Add unit and storage-parity tests covering migration upgrade on existing databases, validation bounds, refresh preservation versus reclaim reset, and `SessionFilter::conversation_id` matching across `InMemoryStore` and `SqliteStore`.
