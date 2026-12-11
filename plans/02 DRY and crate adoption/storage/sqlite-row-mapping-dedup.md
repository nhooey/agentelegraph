---
state: implemented
needs: []
touches:
  - src/storage/sqlite/sessions.rs
observed-commit: d98b8ae
---

# Deduplicate SQLite session row mapping

## Observed state

`src/storage/sqlite/sessions.rs` defines two near-identical local row structs (`RawPeerRow` in `list_sessions_sql` and `RawSessionRow` in `get_session_sql`) that extract the exact same eight core `sessions` table columns (`session_id`, `vendor`, `workspace`, `description`, `supports_claude_channel`, `mode`, `registered_at_ms`, `last_seen_at_ms`, with `get_session_sql` also reading `exited_at_ms`) and repeat the same `SessionId::parse`, `ClientVendor::parse`, `RegisterMode::parse`, `TimestampMs::new`, and `supports_channel != 0` conversions.

## Desired state

- `src/storage/sqlite/sessions.rs` defines one shared `RawSessionRow` + `RawSessionRow::from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self>` and `decode_session_record(raw: RawSessionRow) -> Result<SessionRecord, StorageError>` helper.
- `get_session_sql` decodes directly via `RawSessionRow::from_row` and `decode_session_record`.
- `list_sessions_sql` reads `RawSessionRow::from_row(row)?` plus column `8` (`unread_count`) and constructs `PeerSummary` from the decoded `SessionRecord` without duplicating column indices or domain parsing.
- SQL queries, ordering, and error behavior remain unchanged, keeping the diff isolated ahead of [Uniform query and outbound status](../../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md).

## Transition

- Extract `RawSessionRow`, `RawSessionRow::from_row`, and `decode_session_record` at module scope in `src/storage/sqlite/sessions.rs`.
- Refactor `list_sessions_sql` and `get_session_sql` to reuse the shared extraction and decoding helpers.
- Run `cargo test` and verify all SQLite storage and differential parity tests pass.
