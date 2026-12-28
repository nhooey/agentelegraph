#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use rusqlite::{Connection, params};
use tempfile::tempdir;

use crate::config::{FlagOverrides, SqliteSynchronous, load_config, load_shipped_defaults};
use crate::core::{
    ClientVendor, DeliveryStatus, Harness, RedeliveryPolicy, RegisterInput, RegisterMode,
    SendMessageInput, SessionId, SessionSecret, TimestampMs,
};
use crate::storage::BrokerStore;

use super::SqliteStore;
use super::migrations::MIGRATIONS;

fn sid(s: &str) -> SessionId {
    SessionId::parse(s).unwrap()
}

fn ts(ms: i64) -> TimestampMs {
    TimestampMs::new(ms).unwrap()
}

#[test]
fn sqlite_persists_sessions_and_messages_across_reopen() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("nested").join("broker.sqlite3");

    {
        let mut store = SqliteStore::open(&db_path, 5000, SqliteSynchronous::Full).unwrap();
        store.health_check().unwrap();
        store
            .register(RegisterInput {
                session_id: sid("agy-1"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/app".to_owned(),
                description: Some("main session".to_owned()),
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-agy-1").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
        store
            .register(RegisterInput {
                session_id: sid("claude-1"),
                vendor: ClientVendor::Known(Harness::ClaudeCode),
                workspace: "/repo/app".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: true,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-claude-1").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
        store
            .send_message(SendMessageInput {
                from_session: sid("claude-1"),
                to_session: sid("agy-1"),
                thread_id: Some("thread-42".to_owned()),
                idempotency_key: None,
                body: "hello across restart".to_owned(),
                metadata: BTreeMap::from([("priority".to_owned(), "high".to_owned())]),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(1_500),
            })
            .unwrap();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let db_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(db_mode, 0o600, "SQLite DB file must be u=rw,go=");
        let dir_mode = std::fs::metadata(db_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "created DB directory must be u=rwx,go=");
    }

    let mut reopened = SqliteStore::open(&db_path, 5000, SqliteSynchronous::Full).unwrap();
    assert!(
        reopened
            .verify_session_secret(&sid("agy-1"), &SessionSecret::parse("sec-agy-1").unwrap())
            .unwrap()
    );
    assert!(
        !reopened
            .verify_session_secret(&sid("agy-1"), &SessionSecret::parse("wrong").unwrap())
            .unwrap()
    );
    let peers = reopened.list_sessions(ts(2_000), 3600).unwrap();
    assert_eq!(peers.len(), 2);
    let agy = peers.iter().find(|p| p.session_id == sid("agy-1")).unwrap();
    assert_eq!(agy.unread_count, 1);
    assert_eq!(agy.mode, RegisterMode::OnDemand);

    let delivered = reopened
        .drain_unread(&sid("agy-1"), ts(2_500), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].body, "hello across restart");
    assert_eq!(delivered[0].thread_id.as_deref(), Some("thread-42"));
    assert_eq!(
        delivered[0].metadata.get("priority").map(String::as_str),
        Some("high")
    );

    let second_drain = reopened
        .drain_unread(&sid("agy-1"), ts(2_600), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert!(second_drain.is_empty());
}

#[test]
fn sqlite_revoke_message_persists_revoked_audit_row_columns() {
    let mut store = SqliteStore::open_in_memory().unwrap();

    for (name, secret) in [("sender", "sec-sender"), ("receiver", "sec-receiver")] {
        store
            .register(RegisterInput {
                session_id: sid(name),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse(secret).unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
    }

    let pending = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: Some("Cancel me".to_owned()),
            idempotency_key: None,
            body: "oops wrong peer".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_100),
        })
        .unwrap()
        .message;

    let revoked = store
        .revoke_message(&sid("sender"), pending.id, ts(1_300))
        .unwrap();
    assert_eq!(revoked.status, DeliveryStatus::Revoked { at: ts(1_300) });

    // Audit row remains in SQLite with delivery_state = 'revoked' and revoked_at_ms set.
    let (state_str, revoked_at_ms): (String, Option<i64>) = store
        .conn
        .query_row(
            "SELECT delivery_state, revoked_at_ms FROM messages WHERE id = ?1",
            params![pending.id.as_i64()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state_str, "revoked");
    assert_eq!(revoked_at_ms, Some(1_300));
}

#[test]
fn sqlite_migrations_upgrade_fresh_and_legacy_databases_idempotently() {
    let expected_versions: Vec<i64> = MIGRATIONS.iter().map(|(v, _)| *v).collect();
    let read_versions = |conn: &Connection| -> Vec<i64> {
        let mut stmt = conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version ASC")
            .unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<Vec<i64>, _>>()
            .unwrap()
    };

    // 1. Fresh database applies every migration in order and reopening is idempotent.
    let dir = tempdir().unwrap();
    let fresh_path = dir.path().join("fresh.sqlite3");
    {
        let store = SqliteStore::open(&fresh_path, 5000, SqliteSynchronous::Full).unwrap();
        assert_eq!(read_versions(&store.conn), expected_versions);
    }
    {
        let store = SqliteStore::open(&fresh_path, 5000, SqliteSynchronous::Full).unwrap();
        assert_eq!(read_versions(&store.conn), expected_versions);
    }

    // 2. Legacy v1 database (with existing session + message) upgrades cleanly to latest.
    let v1_path = dir.path().join("legacy_v1.sqlite3");
    {
        let conn = Connection::open(&v1_path).unwrap();
        conn.execute_batch(MIGRATIONS[0].1).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, 100)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (session_id, vendor, workspace, description, supports_claude_channel, registered_at_ms, last_seen_at_ms)
             VALUES ('legacy-peer', 'codex', '/repo/legacy', NULL, 0, 500, 500)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (from_session, to_session, thread_id, body, metadata_json, delivery_state, created_at_ms, delivered_at_ms)
             VALUES ('sender', 'legacy-peer', NULL, 'survives upgrade', '{}', 'pending', 600, NULL)",
            [],
        )
        .unwrap();
    }

    let mut upgraded = SqliteStore::open(&v1_path, 5000, SqliteSynchronous::Full).unwrap();
    assert_eq!(read_versions(&upgraded.conn), expected_versions);
    let legacy_session = upgraded
        .get_session(&sid("legacy-peer"))
        .unwrap()
        .expect("legacy v1 session must survive upgrade");
    assert_eq!(legacy_session.mode, RegisterMode::Listen);
    let drained = upgraded
        .drain_unread(&sid("legacy-peer"), ts(900), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].body, "survives upgrade");
    assert_eq!(drained[0].status, DeliveryStatus::Delivered { at: ts(900) });

    // 3. Legacy v2, v3, v6, v7, and v14 databases upgrade cleanly without re-running earlier DDL.
    for stop_at in [2_usize, 3_usize, 6_usize, 7_usize, 14_usize] {
        let path = dir.path().join(format!("legacy_v{stop_at}.sqlite3"));
        {
            let conn = Connection::open(&path).unwrap();
            for &(version, sql) in &MIGRATIONS[..stop_at] {
                conn.execute_batch(sql).unwrap();
                conn.execute(
                    "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
                    params![version],
                )
                .unwrap();
            }
        }
        let store = SqliteStore::open(&path, 5000, SqliteSynchronous::Full).unwrap();
        assert_eq!(read_versions(&store.conn), expected_versions);
    }
}

#[test]
fn mcp_sessions_round_trip_preserves_bound_session_and_deletes() {
    use crate::storage::StoredMcpSession;

    let mut store = SqliteStore::open_in_memory().unwrap();
    let mcp_id = "mcp-session-abc123";
    let t1 = TimestampMs::new(1_000).unwrap();
    let t2 = TimestampMs::new(2_000).unwrap();
    let t3 = TimestampMs::new(3_000).unwrap();

    assert!(store.load_mcp_session(mcp_id).unwrap().is_none());

    store
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: mcp_id.to_owned(),
            initialize_params_json: r#"{"protocolVersion":"2025-03-26"}"#.to_owned(),
            bound_session_id: None,
            session_epoch: 1,
            updated_at_ms: t1,
        })
        .unwrap();
    let loaded = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(loaded.mcp_session_id, mcp_id);
    assert_eq!(loaded.bound_session_id, None);
    assert_eq!(loaded.session_epoch, 1);

    let bound = SessionId::parse("agy-peer").unwrap();
    store.bind_mcp_session(mcp_id, &bound, 3, t2).unwrap();
    let loaded_bound = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(loaded_bound.bound_session_id, Some(bound.clone()));
    assert_eq!(loaded_bound.session_epoch, 3);

    // Re-saving initialize params with bound_session_id=None must preserve the existing binding and epoch.
    store
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: mcp_id.to_owned(),
            initialize_params_json: r#"{"protocolVersion":"2025-06-18"}"#.to_owned(),
            bound_session_id: None,
            session_epoch: 1,
            updated_at_ms: t3,
        })
        .unwrap();
    let reloaded = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(reloaded.bound_session_id, Some(bound));
    assert_eq!(reloaded.session_epoch, 3);
    assert_eq!(
        reloaded.initialize_params_json,
        r#"{"protocolVersion":"2025-06-18"}"#
    );

    store.delete_mcp_session(mcp_id).unwrap();
    assert!(store.load_mcp_session(mcp_id).unwrap().is_none());
}

#[test]
fn sqlite_open_applies_configured_synchronous_pragma() {
    // Shipped default is `full` -> SQLite PRAGMA synchronous = 2 (FULL).
    let defaults = load_shipped_defaults().unwrap().config;
    assert_eq!(defaults.storage.synchronous, SqliteSynchronous::Full);
    let full_store =
        SqliteStore::open_in_memory_with_synchronous(defaults.storage.synchronous).unwrap();
    let full_pragma: i64 = full_store
        .conn
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        full_pragma, 2,
        "shipped default must set PRAGMA synchronous = FULL (2)"
    );

    // Sparse YAML override `storage.synchronous: normal` -> SQLite PRAGMA synchronous = 1 (NORMAL).
    let normal_cfg = load_config(
        Some((
            std::path::Path::new("user.yaml"),
            "storage:\n  synchronous: normal\n",
        )),
        &BTreeMap::new(),
        &FlagOverrides::default(),
    )
    .unwrap()
    .config;
    assert_eq!(normal_cfg.storage.synchronous, SqliteSynchronous::Normal);
    let normal_store =
        SqliteStore::open_in_memory_with_synchronous(normal_cfg.storage.synchronous).unwrap();
    let normal_pragma: i64 = normal_store
        .conn
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        normal_pragma, 1,
        "override `normal` must set PRAGMA synchronous = NORMAL (1)"
    );
}

#[test]
fn sqlite_migration_0008_creates_history_indexes_and_avoids_table_scans() {
    use super::messages::{
        SQL_LIST_HISTORY_CALLER_RECENT, SQL_LIST_HISTORY_CALLER_SINCE,
        SQL_LIST_HISTORY_PEER_RECENT, SQL_LIST_HISTORY_PEER_SINCE,
    };

    let store = SqliteStore::open_in_memory().unwrap();

    // 1. Verify all three composite/timestamp indexes exist in sqlite_master.
    let mut index_stmt = store
        .conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'messages'")
        .unwrap();
    let index_names: Vec<String> = index_stmt
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    for expected in [
        "idx_messages_from_id",
        "idx_messages_to_id",
        "idx_messages_created_at",
    ] {
        assert!(
            index_names.iter().any(|name| name == expected),
            "missing expected migration 0008 index {expected}; found {index_names:?}"
        );
    }

    // 2. Verify EXPLAIN QUERY PLAN for all four history SQL variants uses index searches
    //    and never falls back to a full-table `SCAN messages`.
    let explain = |label: &str, sql: &str| -> Vec<String> {
        let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = store.conn.prepare(&explain_sql).unwrap();
        match label {
            "caller_recent" => stmt
                .query_map(params!["hank", Option::<&str>::None, 50_i64], |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
            "caller_since" => stmt
                .query_map(
                    params!["hank", 10_i64, Option::<&str>::None, 50_i64],
                    |row| row.get::<_, String>(3),
                )
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
            "peer_recent" => stmt
                .query_map(
                    params!["hank", "agnes", Option::<&str>::None, 50_i64],
                    |row| row.get::<_, String>(3),
                )
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
            "peer_since" => stmt
                .query_map(
                    params!["hank", "agnes", 10_i64, Some("Deploy"), 50_i64],
                    |row| row.get::<_, String>(3),
                )
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap(),
            _ => unreachable!("unexpected label"),
        }
    };

    for (label, sql) in [
        ("caller_recent", SQL_LIST_HISTORY_CALLER_RECENT),
        ("caller_since", SQL_LIST_HISTORY_CALLER_SINCE),
        ("peer_recent", SQL_LIST_HISTORY_PEER_RECENT),
        ("peer_since", SQL_LIST_HISTORY_PEER_SINCE),
    ] {
        let plan = explain(label, sql);
        let joined = plan.join("\n");
        assert!(
            !joined.contains("SCAN messages"),
            "{label} must not full-table SCAN messages; plan:\n{joined}"
        );
        if matches!(label, "caller_recent" | "caller_since") {
            assert!(
                joined.contains("idx_messages_from_id") && joined.contains("idx_messages_to_id"),
                "{label} must use both idx_messages_from_id and idx_messages_to_id; plan:\n{joined}"
            );
        } else {
            assert!(
                joined.contains("idx_messages_from_id") || joined.contains("idx_messages_to_id"),
                "{label} must use idx_messages_from_id or idx_messages_to_id; plan:\n{joined}"
            );
        }
    }
}

#[test]
fn sqlite_migration_v8_to_v9_backfills_unacked_enforces_check_and_persists_across_reopen() {
    use crate::core::{AckMessageInput, AckState, AckStatus, MessageId};

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("v8_to_v9.sqlite3");

    // 1. Seed a real v8 SQLite database by running migrations 1..=8 manually and inserting
    //    pending, delivered, and revoked messages before migration 9 exists.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )
        .unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|&&(v, _)| v <= 8) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                params![version, 1_000_i64],
            )
            .unwrap();
        }
        for (id, sec) in [("hank", "sec-h"), ("agnes", "sec-a")] {
            conn.execute(
                "INSERT INTO sessions (
                    session_id, vendor, workspace, description, supports_claude_channel,
                    registered_at_ms, last_seen_at_ms, session_secret, mode, exited_at_ms
                 ) VALUES (?1, 'codex', '/repo', NULL, 0, 1000, 1000, ?2, 'listen', NULL)",
                params![id, sec],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO messages (
                id, from_session, to_session, thread_id, body, metadata_json,
                delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms, idempotency_key
             ) VALUES
                (1, 'hank', 'agnes', 'T1', 'pending row', '{}', 'pending', 1100, NULL, NULL, NULL),
                (2, 'hank', 'agnes', 'T1', 'delivered row', '{}', 'delivered', 1200, 1250, NULL, NULL),
                (3, 'hank', 'agnes', 'T1', 'revoked row', '{}', 'revoked', 1300, NULL, 1350, NULL)",
            [],
        )
        .unwrap();
    }

    // 2. Open via SqliteStore::open -> runs forward migration 0009.
    {
        let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();

        let version: i64 = store
            .conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, MIGRATIONS.last().unwrap().0);

        for id in [1_i64, 2, 3] {
            let msg = store
                .get_message(&sid("hank"), MessageId::new(id).unwrap())
                .unwrap();
            assert_eq!(msg.ack_state, AckState::Unacked);
            assert_eq!(msg.ack_updated_at_ms, None);
            assert_eq!(msg.ack_note, None);
        }

        // SQLite CHECK constraint rejects invalid ack_state values at the DB layer.
        let bad_insert = store
            .conn
            .execute("UPDATE messages SET ack_state = 'bogus' WHERE id = 2", []);
        assert!(
            bad_insert.is_err(),
            "SQLite CHECK constraint must reject invalid ack_state values"
        );

        // Transition message 2 to started -> finished with a note.
        store
            .ack_message(AckMessageInput {
                caller_session: sid("agnes"),
                message_id: MessageId::new(2).unwrap(),
                status: AckStatus::Started,
                note: Some("building".to_owned()),
                now: ts(1_400),
            })
            .unwrap();
        store
            .ack_message(AckMessageInput {
                caller_session: sid("agnes"),
                message_id: MessageId::new(2).unwrap(),
                status: AckStatus::Finished,
                note: Some("green".to_owned()),
                now: ts(1_500),
            })
            .unwrap();
    }

    // 3. Reopen database and confirm ack state, timestamp, and note survived cleanly.
    let reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let reloaded = reopened
        .get_message(&sid("hank"), MessageId::new(2).unwrap())
        .unwrap();
    assert_eq!(reloaded.ack_state, AckState::Finished);
    assert_eq!(reloaded.ack_updated_at_ms, Some(ts(1_500)));
    assert_eq!(reloaded.ack_note.as_deref(), Some("green"));
    assert_eq!(reloaded.status, DeliveryStatus::Delivered { at: ts(1_250) });
}

#[test]
fn sqlite_migration_v9_to_v10_backfills_lease_defaults_enforces_checks_and_persists_across_reopen()
{
    use crate::core::{AckState, MessageId};

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("v9_to_v10.sqlite3");

    // 1. Seed a real v9 SQLite database by running migrations 1..=9 and inserting rows.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )
        .unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|&&(v, _)| v <= 9) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                params![version, 1_000_i64],
            )
            .unwrap();
        }
        for (id, sec) in [("hank", "sec-h"), ("agnes", "sec-a")] {
            conn.execute(
                "INSERT INTO sessions (
                    session_id, vendor, workspace, description, supports_claude_channel,
                    registered_at_ms, last_seen_at_ms, session_secret, mode, exited_at_ms
                 ) VALUES (?1, 'codex', '/repo', NULL, 0, 1000, 1000, ?2, 'listen', NULL)",
                params![id, sec],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO messages (
                id, from_session, to_session, thread_id, body, metadata_json,
                delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms, idempotency_key,
                ack_state, ack_updated_at_ms, ack_note
             ) VALUES
                (1, 'hank', 'agnes', 'T1', 'legacy pending', '{}', 'pending', 1100, NULL, NULL, NULL, 'unacked', NULL, NULL),
                (2, 'hank', 'agnes', 'T1', 'legacy delivered', '{}', 'delivered', 1200, 1250, NULL, NULL, 'accepted', 1300, 'ok')",
            [],
        )
        .unwrap();
    }

    // 2. Open via SqliteStore::open -> runs forward migration 0010.
    let leased_id = {
        let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
        let version: i64 = store
            .conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, MIGRATIONS.last().unwrap().0);

        for id in [1_i64, 2] {
            let msg = store
                .get_message(&sid("hank"), MessageId::new(id).unwrap())
                .unwrap();
            assert!(!msg.require_ack);
            assert_eq!(msg.ack_timeout_seconds, None);
            assert_eq!(msg.ack_deadline_at_ms, None);
            assert_eq!(msg.delivery_attempts, 0);
            assert!(!msg.is_ack_expired(ts(999_999)));
        }

        // SQLite CHECK constraints reject invalid require_ack, ack_timeout_seconds, and delivery_attempts.
        assert!(
            store
                .conn
                .execute("UPDATE messages SET require_ack = 2 WHERE id = 1", [])
                .is_err()
        );
        assert!(
            store
                .conn
                .execute(
                    "UPDATE messages SET ack_timeout_seconds = 0 WHERE id = 1",
                    []
                )
                .is_err()
        );
        assert!(
            store
                .conn
                .execute(
                    "UPDATE messages SET delivery_attempts = -1 WHERE id = 1",
                    []
                )
                .is_err()
        );

        // Send and drain a new require_ack message, verifying lease columns persist across reopen.
        let leased = store
            .send_message(SendMessageInput {
                from_session: sid("hank"),
                to_session: sid("agnes"),
                thread_id: Some("Lease".to_owned()),
                idempotency_key: None,
                body: "ack required".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: true,
                ack_timeout_seconds: Some(30),
                unread_alert_at: None,
                now: ts(2_000),
            })
            .unwrap()
            .message;

        let drained = store
            .drain_unread(&sid("agnes"), ts(2_500), RedeliveryPolicy::DISABLED)
            .unwrap();
        assert_eq!(drained.len(), 2);
        let delivered_leased = drained.iter().find(|m| m.id == leased.id).unwrap();
        assert!(delivered_leased.require_ack);
        assert_eq!(delivered_leased.ack_timeout_seconds, Some(30));
        assert_eq!(delivered_leased.ack_deadline_at_ms, Some(ts(32_500)));
        assert_eq!(delivered_leased.delivery_attempts, 1);

        leased.id
    };

    // 3. Reopen database and verify lease fields survive and redelivery works cleanly after expiry.
    let mut reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let reloaded = reopened.get_message(&sid("hank"), leased_id).unwrap();
    assert!(reloaded.require_ack);
    assert_eq!(reloaded.ack_state, AckState::Unacked);
    assert_eq!(reloaded.ack_timeout_seconds, Some(30));
    assert_eq!(reloaded.ack_deadline_at_ms, Some(ts(32_500)));
    assert_eq!(reloaded.delivery_attempts, 1);
    assert!(!reloaded.is_ack_expired(ts(32_499)));
    assert!(reloaded.is_ack_expired(ts(32_500)));

    let redelivered = reopened
        .drain_unread(&sid("agnes"), ts(35_000), RedeliveryPolicy::enabled(2))
        .unwrap();
    assert_eq!(redelivered.len(), 1);
    assert_eq!(redelivered[0].id, leased_id);
    assert_eq!(redelivered[0].delivery_attempts, 2);
    assert_eq!(redelivered[0].ack_deadline_at_ms, Some(ts(65_000)));
}

#[test]
fn sqlite_migration_v11_to_v13_backfills_session_metadata_creates_index_and_persists_across_reopen()
{
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("v11_to_v13.sqlite3");

    // 1. Seed a real pre-0013 SQLite database by running migrations <= 11 and inserting a legacy session.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )
        .unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|&&(v, _)| v <= 11) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                params![version, 1_000_i64],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO sessions (
                session_id, vendor, workspace, description, supports_claude_channel,
                registered_at_ms, last_seen_at_ms, session_secret, mode, exited_at_ms
             ) VALUES ('legacy-v11', 'antigravity', '/repo/legacy', 'before 0013', 0, 1000, 1000, 'sec-legacy', 'listen', NULL)",
            [],
        )
        .unwrap();
    }

    // 2. Open via SqliteStore::open -> runs forward migration 0013 cleanly.
    {
        let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();

        let applied_13: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM schema_migrations WHERE version = 13",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(applied_13, 1);

        let index_exists: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND tbl_name = 'sessions' AND name = 'idx_sessions_conversation_id'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            index_exists, 1,
            "migration 0013 must create idx_sessions_conversation_id"
        );

        // Existing pre-0013 row defaults to conversation_id = None and metadata = {}.
        let legacy = store
            .get_session(&sid("legacy-v11"))
            .unwrap()
            .expect("legacy v11 session must survive upgrade");
        assert_eq!(legacy.conversation_id, None);
        assert!(legacy.metadata.is_empty());

        // Register a new session with conversation_id + metadata and refresh it.
        store
            .register(RegisterInput {
                session_id: sid("modern-v13"),
                vendor: ClientVendor::Known(Harness::ClaudeCode),
                workspace: "/repo/modern".to_owned(),
                description: Some("with metadata".to_owned()),
                conversation_id: Some("  conv-v13-uuid  ".to_owned()),
                metadata: BTreeMap::from([
                    ("transcript_path".to_owned(), "/tmp/v13.jsonl".to_owned()),
                    ("tmux_pane".to_owned(), "%7".to_owned()),
                ]),
                supports_claude_channel: true,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-modern").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(2_000),
            })
            .unwrap();
    }

    // 3. Reopen database to verify migration idempotency and durability of conversation_id + metadata.
    let mut reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    reopened.migrate().unwrap();

    let modern = reopened
        .get_session(&sid("modern-v13"))
        .unwrap()
        .expect("modern session must survive reopen");
    assert_eq!(modern.conversation_id.as_deref(), Some("conv-v13-uuid"));
    assert_eq!(
        modern.metadata,
        BTreeMap::from([
            ("tmux_pane".to_owned(), "%7".to_owned()),
            ("transcript_path".to_owned(), "/tmp/v13.jsonl".to_owned()),
        ])
    );

    let peers = reopened.list_sessions(ts(2_500), 3_600).unwrap();
    let listed_modern = peers
        .iter()
        .find(|p| p.session_id == sid("modern-v13"))
        .unwrap();
    assert_eq!(
        listed_modern.conversation_id.as_deref(),
        Some("conv-v13-uuid")
    );
    assert_eq!(listed_modern.metadata, modern.metadata);
}

#[test]
fn sqlite_migration_v13_before_v12_applies_0012_backfills_and_persists_alerts_across_reopen() {
    use crate::core::MessageId;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("v13_without_v12.sqlite3");

    // 1. Seed a database that already applied migrations 1..=11 and 13 (missing 12).
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )
        .unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|&&(v, _)| v <= 13 && v != 12) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, ?2)",
                params![version, 1_000_i64],
            )
            .unwrap();
        }
        for (id, sec) in [("sender", "sec-s"), ("receiver", "sec-r")] {
            conn.execute(
                "INSERT INTO sessions (
                    session_id, vendor, workspace, description, supports_claude_channel,
                    registered_at_ms, last_seen_at_ms, session_secret, mode, exited_at_ms,
                    conversation_id, metadata_json
                 ) VALUES (?1, 'codex', '/repo', NULL, 0, 1000, 1000, ?2, 'listen', NULL, NULL, '{}')",
                params![id, sec],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO messages (
                id, from_session, to_session, thread_id, body, metadata_json,
                delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms, idempotency_key,
                ack_state, ack_updated_at_ms, ack_note, require_ack, ack_timeout_seconds,
                ack_deadline_at_ms, delivery_attempts
             ) VALUES (
                1, 'sender', 'receiver', 'legacy', 'pre-0012 pending', '{}',
                'pending', 1100, NULL, NULL, NULL,
                'unacked', NULL, NULL, 0, NULL, NULL, 0
             )",
            [],
        )
        .unwrap();
    }

    // 2. Reopen via SqliteStore::open -> detects missing version 12 via BTreeSet and applies 0012 cleanly.
    let (claimed_id, pending_due_id) = {
        let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();

        let versions: Vec<i64> = {
            let mut stmt = store
                .conn
                .prepare("SELECT version FROM schema_migrations ORDER BY version ASC")
                .unwrap();
            stmt.query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let expected_versions: Vec<i64> = MIGRATIONS.iter().map(|(v, _)| *v).collect();
        assert_eq!(versions, expected_versions);

        let index_exists: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND tbl_name = 'messages' AND name = 'idx_messages_due_unread_alerts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            index_exists, 1,
            "migration 0012 must create idx_messages_due_unread_alerts"
        );

        // Pre-0012 message backfills to None alert timestamps and is never spuriously claimed.
        let legacy = store
            .get_message(&sid("sender"), MessageId::new(1).unwrap())
            .unwrap();
        assert_eq!(legacy.unread_alert_at, None);
        assert_eq!(legacy.unread_alert_sent_at, None);

        let m_claimed = store
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: Some("t-alert".to_owned()),
                idempotency_key: None,
                body: "claim before restart".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: Some(ts(5_000)),
                now: ts(2_000),
            })
            .unwrap()
            .message;
        let m_pending = store
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: Some("t-alert".to_owned()),
                idempotency_key: None,
                body: "claim after restart".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: Some(ts(8_000)),
                now: ts(2_100),
            })
            .unwrap()
            .message;

        let claimed = store.claim_due_unread_alerts(ts(6_000), 10).unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].id, m_claimed.id);
        assert_eq!(claimed[0].unread_alert_sent_at, Some(ts(6_000)));

        (m_claimed.id, m_pending.id)
    };

    // 3. Reopen database: migration is idempotent, claimed row stays sent (never double-claimed),
    //    and pending due row claims cleanly after restart.
    let mut reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    reopened.migrate().unwrap();

    let reloaded_claimed = reopened.get_message(&sid("sender"), claimed_id).unwrap();
    assert_eq!(reloaded_claimed.unread_alert_at, Some(ts(5_000)));
    assert_eq!(reloaded_claimed.unread_alert_sent_at, Some(ts(6_000)));

    let claimed_after_restart = reopened.claim_due_unread_alerts(ts(10_000), 10).unwrap();
    assert_eq!(claimed_after_restart.len(), 1);
    assert_eq!(claimed_after_restart[0].id, pending_due_id);
    assert_eq!(claimed_after_restart[0].unread_alert_at, Some(ts(8_000)));
    assert_eq!(
        claimed_after_restart[0].unread_alert_sent_at,
        Some(ts(10_000))
    );
    assert!(
        reopened
            .claim_due_unread_alerts(ts(10_000), 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn sqlite_explain_claim_due_unread_alerts_uses_partial_index_without_table_scan_or_temp_sort() {
    use super::messages::SQL_SELECT_DUE_UNREAD_ALERTS;

    let mut store = SqliteStore::open_in_memory().unwrap();
    for (name, secret) in [("sender", "sec-s"), ("receiver", "sec-r")] {
        store
            .register(RegisterInput {
                session_id: sid(name),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse(secret).unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
    }
    for i in 0..50_i64 {
        store
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: None,
                idempotency_key: None,
                body: format!("msg-{i}"),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: (i % 5 == 0).then(|| ts(10_000 + i * 1_000)),
                now: ts(1_000 + i * 100),
            })
            .unwrap();
    }
    store.conn.execute_batch("ANALYZE;").unwrap();

    let explain_sql = format!("EXPLAIN QUERY PLAN {SQL_SELECT_DUE_UNREAD_ALERTS}");
    let mut stmt = store.conn.prepare(&explain_sql).unwrap();
    let plan: Vec<String> = stmt
        .query_map(params![25_000_i64, 10_i64], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let joined = plan.join("\n");
    assert!(
        joined.contains("idx_messages_due_unread_alerts"),
        "claim_due_unread_alerts must use partial index idx_messages_due_unread_alerts; plan:\n{joined}"
    );
    assert!(
        !joined.to_ascii_uppercase().contains("SCAN MESSAGES"),
        "claim_due_unread_alerts must not full-table SCAN messages; plan:\n{joined}"
    );
    assert!(
        !joined
            .to_ascii_uppercase()
            .contains("USE TEMP B-TREE FOR ORDER BY"),
        "claim_due_unread_alerts must not use a temp B-tree sort; plan:\n{joined}"
    );
}

#[test]
fn sqlite_migration_0014_adds_ack_expiry_alert_column_index_and_persists_across_reopen() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("legacy-pre-0014.sqlite3");

    // 1. Seed a database migrated only through 0013 (missing 0014).
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )
        .unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|(v, _)| *v < 14) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 1000)",
                params![version],
            )
            .unwrap();
        }
        for (id, sec) in [("sender", "sec-s"), ("receiver", "sec-r")] {
            conn.execute(
                "INSERT INTO sessions (
                    session_id, vendor, workspace, description, supports_claude_channel,
                    registered_at_ms, last_seen_at_ms, session_secret, mode, exited_at_ms,
                    conversation_id, metadata_json
                 ) VALUES (?1, 'codex', '/repo', NULL, 0, 1000, 1000, ?2, 'listen', NULL, NULL, '{}')",
                params![id, sec],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO messages (
                id, from_session, to_session, thread_id, body, metadata_json,
                delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms, idempotency_key,
                ack_state, ack_updated_at_ms, ack_note, require_ack, ack_timeout_seconds,
                ack_deadline_at_ms, delivery_attempts, unread_alert_at_ms, unread_alert_sent_at_ms
             ) VALUES
             (
                1, 'sender', 'receiver', 'legacy', 'pre-0014 started', '{}',
                'delivered', 1100, 1200, NULL, NULL,
                'started', 1300, 'running', 1, 5, 6300, 1, NULL, NULL
             ),
             (
                2, 'sender', 'receiver', 'legacy', 'pre-0014 finished stale deadline', '{}',
                'delivered', 1100, 1200, NULL, NULL,
                'finished', 1400, 'done', 1, 5, 6200, 1, NULL, NULL
             ),
             (
                3, 'sender', 'receiver', 'legacy', 'pre-0014 revoked stale deadline', '{}',
                'revoked', 1100, NULL, 1500, NULL,
                'unacked', NULL, NULL, 1, 5, 6200, 0, NULL, NULL
             )",
            [],
        )
        .unwrap();
    }

    // 2. Reopen via SqliteStore::open -> detects missing version 14 via BTreeSet and applies 0014 cleanly.
    use crate::core::MessageId;
    {
        let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
        let index_exists: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND tbl_name = 'messages' AND name = 'idx_messages_due_ack_expiry_alerts'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            index_exists, 1,
            "migration 0014 must create idx_messages_due_ack_expiry_alerts"
        );

        let legacy = store
            .get_message(&sid("sender"), MessageId::new(1).unwrap())
            .unwrap();
        assert_eq!(legacy.ack_expiry_alert_sent_at, None);

        // Migration 0014 clears stale non-NULL ack_deadline_at_ms on legacy finished and revoked rows.
        let legacy_finished = store
            .get_message(&sid("sender"), MessageId::new(2).unwrap())
            .unwrap();
        assert_eq!(legacy_finished.ack_deadline_at_ms, None);
        let legacy_revoked = store
            .get_message(&sid("sender"), MessageId::new(3).unwrap())
            .unwrap();
        assert_eq!(legacy_revoked.ack_deadline_at_ms, None);

        let claimed = store.claim_due_ack_expiry_alerts(ts(7_000), 10).unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].id, MessageId::new(1).unwrap());
        assert_eq!(claimed[0].ack_expiry_alert_sent_at, Some(ts(7_000)));
    }

    // 3. Reopen database: claimed row stays marked and is never double-claimed across restart.
    let mut reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    reopened.migrate().unwrap();
    let reloaded = reopened
        .get_message(&sid("sender"), MessageId::new(1).unwrap())
        .unwrap();
    assert_eq!(reloaded.ack_expiry_alert_sent_at, Some(ts(7_000)));
    assert!(
        reopened
            .claim_due_ack_expiry_alerts(ts(9_000), 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn sqlite_explain_claim_due_ack_expiry_alerts_uses_partial_index_without_table_scan_or_temp_sort() {
    use super::messages::SQL_SELECT_DUE_ACK_EXPIRY_ALERTS;
    use crate::core::{AckMessageInput, AckStatus};

    let mut store = SqliteStore::open_in_memory().unwrap();
    for (name, secret) in [("sender", "sec-s"), ("receiver", "sec-r")] {
        store
            .register(RegisterInput {
                session_id: sid(name),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse(secret).unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
    }
    for i in 0..50_i64 {
        let msg = store
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: None,
                idempotency_key: None,
                body: format!("job-{i}"),
                metadata: BTreeMap::new(),
                require_ack: true,
                ack_timeout_seconds: Some(10),
                unread_alert_at: None,
                now: ts(1_000 + i * 100),
            })
            .unwrap()
            .message;
        store
            .drain_unread(
                &sid("receiver"),
                ts(2_000 + i * 100),
                RedeliveryPolicy::DISABLED,
            )
            .unwrap();
        if i % 5 == 0 {
            store
                .ack_message(AckMessageInput {
                    caller_session: sid("receiver"),
                    message_id: msg.id,
                    status: AckStatus::Started,
                    note: None,
                    now: ts(3_000 + i * 100),
                })
                .unwrap();
        }
    }
    store.conn.execute_batch("ANALYZE;").unwrap();

    let explain_sql = format!("EXPLAIN QUERY PLAN {SQL_SELECT_DUE_ACK_EXPIRY_ALERTS}");
    let mut stmt = store.conn.prepare(&explain_sql).unwrap();
    let plan: Vec<String> = stmt
        .query_map(params![25_000_i64, 10_i64], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let joined = plan.join("\n");
    assert!(
        joined.contains("idx_messages_due_ack_expiry_alerts"),
        "claim_due_ack_expiry_alerts must use partial index idx_messages_due_ack_expiry_alerts; plan:\n{joined}"
    );
    assert!(
        !joined.to_ascii_uppercase().contains("SCAN MESSAGES"),
        "claim_due_ack_expiry_alerts must not full-table SCAN messages; plan:\n{joined}"
    );
    assert!(
        !joined
            .to_ascii_uppercase()
            .contains("USE TEMP B-TREE FOR ORDER BY"),
        "claim_due_ack_expiry_alerts must not use a temp B-tree sort; plan:\n{joined}"
    );
}

#[test]
fn sqlite_explain_requeue_expired_pre_start_leases_uses_partial_index_without_table_scan() {
    use super::messages::SQL_REQUEUE_EXPIRED_PRE_START_LEASES;
    use crate::core::{AckMessageInput, AckStatus};

    let mut store = SqliteStore::open_in_memory().unwrap();
    for (name, secret) in [("sender", "sec-s"), ("receiver", "sec-r")] {
        store
            .register(RegisterInput {
                session_id: sid(name),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse(secret).unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
    }
    for i in 0..50_i64 {
        let msg = store
            .send_message(SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("receiver"),
                thread_id: None,
                idempotency_key: None,
                body: format!("job-{i}"),
                metadata: BTreeMap::new(),
                require_ack: i % 4 == 0,
                ack_timeout_seconds: (i % 4 == 0).then_some(10),
                unread_alert_at: None,
                now: ts(1_000 + i * 100),
            })
            .unwrap()
            .message;
        store
            .drain_unread(
                &sid("receiver"),
                ts(2_000 + i * 100),
                RedeliveryPolicy::DISABLED,
            )
            .unwrap();
        if i % 8 == 0 {
            store
                .ack_message(AckMessageInput {
                    caller_session: sid("receiver"),
                    message_id: msg.id,
                    status: AckStatus::Accepted,
                    note: None,
                    now: ts(2_500 + i * 100),
                })
                .unwrap();
        }
    }
    store.conn.execute_batch("ANALYZE;").unwrap();

    let explain_sql = format!("EXPLAIN QUERY PLAN {SQL_REQUEUE_EXPIRED_PRE_START_LEASES}");
    let mut stmt = store.conn.prepare(&explain_sql).unwrap();
    let plan: Vec<String> = stmt
        .query_map(params!["receiver", 25_000_i64, 3_i64], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let joined = plan.join("\n");
    assert!(
        joined.contains("idx_messages_ack_lease_expiry"),
        "drain_unread requeue UPDATE must use partial index idx_messages_ack_lease_expiry; plan:\n{joined}"
    );
    assert!(
        !joined.to_ascii_uppercase().contains("SCAN MESSAGES"),
        "drain_unread requeue UPDATE must not full-table SCAN messages; plan:\n{joined}"
    );
}

/// Counts WAL commit frames (`db_size > 0` in the 24-byte WAL frame header) in `db_path-wal`.
fn count_wal_commit_frames(db_path: &std::path::Path) -> usize {
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = std::path::PathBuf::from(wal_os);
    let Ok(bytes) = std::fs::read(&wal_path) else {
        return 0;
    };
    if bytes.len() < 32 {
        return 0;
    }
    let page_size = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    if page_size == 0 {
        return 0;
    }
    let frame_size = 24 + page_size;
    let mut offset = 32;
    let mut commits = 0;
    while offset + frame_size <= bytes.len() {
        let db_size = u32::from_be_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]);
        if db_size > 0 {
            commits += 1;
        }
        offset += frame_size;
    }
    commits
}

#[test]
fn sqlite_send_messages_batch_rolls_back_on_mid_batch_failure_and_commits_in_one_transaction() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("batch-atomic.sqlite3");
    let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();

    for (name, secret) in [
        ("sender", "sec-s"),
        ("worker-1", "sec-1"),
        ("worker-2", "sec-2"),
        ("worker-3", "sec-3"),
    ] {
        store
            .register(RegisterInput {
                session_id: sid(name),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse(secret).unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
    }

    // Inject a mid-batch SQLite failure on the 2nd recipient.
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_worker_2
             BEFORE INSERT ON messages
             WHEN NEW.to_session = 'worker-2'
             BEGIN
                 SELECT RAISE(ABORT, 'injected mid-batch failure');
             END;",
        )
        .unwrap();

    let batch_inputs = |now_ms: i64| -> Vec<SendMessageInput> {
        ["worker-1", "worker-2", "worker-3"]
            .into_iter()
            .map(|target| SendMessageInput {
                from_session: sid("sender"),
                to_session: sid(target),
                thread_id: Some("broadcast".to_owned()),
                idempotency_key: None,
                body: "all or nothing".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(now_ms),
            })
            .collect()
    };

    let err = store.send_messages_batch(batch_inputs(2_000)).unwrap_err();
    assert!(matches!(err, crate::storage::StorageError::Sqlite(_)));
    let count_after_abort: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        count_after_abort, 0,
        "injected mid-batch failure must roll back worker-1 insert"
    );

    // Drop the trigger and verify a 3-recipient batch commits in exactly ONE SQLite transaction.
    store
        .conn
        .execute_batch("DROP TRIGGER fail_worker_2;")
        .unwrap();
    let commits_before = count_wal_commit_frames(&db_path);
    let stored = store.send_messages_batch(batch_inputs(3_000)).unwrap();
    let commits_after = count_wal_commit_frames(&db_path);

    assert_eq!(stored.len(), 3);
    assert_eq!(
        commits_after - commits_before,
        1,
        "send_messages_batch must commit all recipients in a single WAL transaction"
    );
}

#[test]
fn sqlite_claim_and_enqueue_due_alerts_rolls_back_atomically_and_commits_in_one_transaction() {
    use std::collections::BTreeSet;

    use crate::core::{AckMessageInput, AckStatus, AlertSweepKind};
    use crate::storage::AlertSweepContext;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("alerts-atomic.sqlite3");
    let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();

    for (name, secret) in [("alice", "sec-a"), ("bob", "sec-b")] {
        store
            .register(RegisterInput {
                session_id: sid(name),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse(secret).unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
    }

    // Seed two due unread alerts and two due ack-expiry alerts.
    let u1 = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("u1".to_owned()),
            idempotency_key: None,
            body: "unread 1".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: Some(ts(5_000)),
            now: ts(1_100),
        })
        .unwrap()
        .message;
    let u2 = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("u2".to_owned()),
            idempotency_key: None,
            body: "unread 2".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: Some(ts(5_000)),
            now: ts(1_200),
        })
        .unwrap()
        .message;

    let a1 = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("a1".to_owned()),
            idempotency_key: None,
            body: "ack 1".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(1_300),
        })
        .unwrap()
        .message;
    let a2 = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("a2".to_owned()),
            idempotency_key: None,
            body: "ack 2".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(1_400),
        })
        .unwrap()
        .message;
    for id in [a1.id, a2.id] {
        store
            .ack_message(AckMessageInput {
                caller_session: sid("bob"),
                message_id: id,
                status: AckStatus::Started,
                note: None,
                now: ts(2_000),
            })
            .unwrap();
    }

    // Fail mid-batch on the 2nd synthetic alert for both UnreadTimeout ('u2') and AckExpiry ('a2').
    store
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER fail_second_alert
             BEFORE INSERT ON messages
             WHEN NEW.from_session = '_broker' AND NEW.thread_id IN ('u2', 'a2')
             BEGIN
                 SELECT RAISE(ABORT, 'injected alert insert failure');
             END;",
        )
        .unwrap();

    let listeners = BTreeSet::new();
    let unread_ctx = AlertSweepContext {
        now: ts(5_000),
        limit: 10,
        session_ttl_seconds: 3_600,
        active_listeners: &listeners,
    };
    let unread_err = store
        .claim_and_enqueue_due_alerts(AlertSweepKind::UnreadTimeout, &unread_ctx)
        .unwrap_err();
    assert!(matches!(
        unread_err,
        crate::storage::StorageError::Sqlite(_)
    ));
    assert_eq!(
        store
            .get_message(&sid("alice"), u1.id)
            .unwrap()
            .unread_alert_sent_at,
        None,
        "u1 unread_alert_sent_at stamp must roll back on mid-batch failure"
    );
    assert_eq!(
        store
            .get_message(&sid("alice"), u2.id)
            .unwrap()
            .unread_alert_sent_at,
        None,
        "u2 unread_alert_sent_at stamp must roll back on mid-batch failure"
    );

    let ack_ctx = AlertSweepContext {
        now: ts(12_000),
        limit: 10,
        session_ttl_seconds: 3_600,
        active_listeners: &listeners,
    };
    let ack_err = store
        .claim_and_enqueue_due_alerts(AlertSweepKind::AckExpiry, &ack_ctx)
        .unwrap_err();
    assert!(matches!(ack_err, crate::storage::StorageError::Sqlite(_)));
    assert_eq!(
        store
            .get_message(&sid("alice"), a1.id)
            .unwrap()
            .ack_expiry_alert_sent_at,
        None,
        "a1 ack_expiry_alert_sent_at stamp must roll back on mid-batch failure"
    );
    assert_eq!(
        store
            .get_message(&sid("alice"), a2.id)
            .unwrap()
            .ack_expiry_alert_sent_at,
        None,
        "a2 ack_expiry_alert_sent_at stamp must roll back on mid-batch failure"
    );

    let synthetic_count: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE from_session = '_broker'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        synthetic_count, 0,
        "rolled-back alert sweeps must persist zero synthetic alerts"
    );

    // Drop the trigger and confirm each sweep commits in exactly ONE WAL transaction.
    store
        .conn
        .execute_batch("DROP TRIGGER fail_second_alert;")
        .unwrap();

    let commits_before_unread = count_wal_commit_frames(&db_path);
    let unread_ok = store
        .claim_and_enqueue_due_alerts(AlertSweepKind::UnreadTimeout, &unread_ctx)
        .unwrap();
    let commits_after_unread = count_wal_commit_frames(&db_path);
    assert_eq!(unread_ok.claimed_count, 2);
    assert_eq!(unread_ok.enqueued.len(), 2);
    assert_eq!(commits_after_unread - commits_before_unread, 1);

    let commits_before_ack = count_wal_commit_frames(&db_path);
    let ack_ok = store
        .claim_and_enqueue_due_alerts(AlertSweepKind::AckExpiry, &ack_ctx)
        .unwrap();
    let commits_after_ack = count_wal_commit_frames(&db_path);
    assert_eq!(ack_ok.claimed_count, 2);
    assert_eq!(ack_ok.enqueued.len(), 2);
    assert_eq!(commits_after_ack - commits_before_ack, 1);
}

#[cfg(unix)]
#[test]
fn sqlite_open_tightens_existing_parent_dir_and_holds_wal_shm_0600_across_checkpointed_reopen() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let parent = dir.path().join("preexisting");
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

    let db_path = parent.join("broker.sqlite3");
    let wal_path = parent.join("broker.sqlite3-wal");
    let shm_path = parent.join("broker.sqlite3-shm");

    let assert_modes = |phase: &str| {
        let dir_mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "{phase}: parent dir must be 0o700");
        for (label, path) in [(".db", &db_path), ("-wal", &wal_path), ("-shm", &shm_path)] {
            assert!(path.exists(), "{phase}: {label} must exist");
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{phase}: {label} must be 0o600");
        }
    };

    // 1. Fresh open tightens pre-existing 0o755 parent to 0o700 and creates 0o600 .db/-wal/-shm.
    {
        let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
        assert_modes("fresh open");

        store
            .register(RegisterInput {
                session_id: sid("alpha"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-alpha").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
        assert_modes("after initial write");

        // Checkpoint cleanly before closing.
        let _: (i64, i64, i64) = store
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
    }

    // Loosen parent dir back to 0o755 to verify reopen also enforces 0o700.
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 2. Reopen after clean checkpointed close preserves 0o700/0o600 both immediately and after writing again.
    {
        let mut reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
        assert_modes("reopen before write");

        reopened
            .send_message(SendMessageInput {
                from_session: sid("alpha"),
                to_session: sid("alpha"),
                thread_id: None,
                idempotency_key: None,
                body: "post-reopen write".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(2_000),
            })
            .unwrap();
        assert_modes("reopen after write");
    }
}

#[test]
fn sqlite_migration_0014_to_0015_defaults_session_epoch_and_creates_binding_index() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("upgrade_14_to_15.sqlite3");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )
        .unwrap();
        for &(version, sql) in &MIGRATIONS[..14] {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
                params![version],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO sessions (session_id, vendor, workspace, description, supports_claude_channel, mode, registered_at_ms, last_seen_at_ms, session_secret, metadata_json)
             VALUES ('legacy-14', 'codex', '/repo/14', NULL, 0, 'listen', 1000, 1000, 'sec-14', '{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO mcp_sessions (mcp_session_id, initialize_params_json, bound_session_id, updated_at_ms)
             VALUES ('mcp-legacy-14', '{}', 'legacy-14', 1000)",
            [],
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let session = store
        .get_session(&sid("legacy-14"))
        .unwrap()
        .expect("v14 session must survive migration 0015");
    assert_eq!(session.session_epoch, 1);

    let mcp_session = store
        .load_mcp_session("mcp-legacy-14")
        .unwrap()
        .expect("v14 mcp_session must survive migration 0015");
    assert_eq!(mcp_session.bound_session_id, Some(sid("legacy-14")));
    assert_eq!(mcp_session.session_epoch, 1);

    let index_exists: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_mcp_sessions_bound_session_id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(index_exists, 1);
}

#[test]
fn sqlite_migration_rejects_newer_schema_version_downgrade() {
    use crate::storage::StorageError;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("future.sqlite3");
    let latest_known = MIGRATIONS.iter().map(|(v, _)| *v).max().unwrap();

    {
        let store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
                params![latest_known + 1],
            )
            .unwrap();
    }

    let err = match SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full) {
        Ok(_) => panic!("expected downgrade rejection for newer schema version"),
        Err(err) => err,
    };
    assert!(
        matches!(
            err,
            StorageError::SchemaVersionTooNew { found, supported }
                if found == latest_known + 1 && supported == latest_known
        ),
        "unexpected error: {err:?}"
    );
}

#[test]
fn sqlite_migration_v10_to_v12_and_out_of_order_upgrade_preserve_rows_and_indexes() {
    let dir = tempdir().unwrap();
    let v10_path = dir.path().join("legacy_v10.sqlite3");
    {
        let conn = Connection::open(&v10_path).unwrap();
        for &(version, sql) in &MIGRATIONS[..10] {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
                params![version],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO sessions (session_id, vendor, workspace, description, supports_claude_channel, mode, registered_at_ms, last_seen_at_ms, session_secret)
             VALUES ('v10-peer', 'codex', '/repo/v10', NULL, 0, 'listen', 1000, 1000, 'sec-v10')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (from_session, to_session, thread_id, body, metadata_json, delivery_state, created_at_ms, delivered_at_ms)
             VALUES ('sender', 'v10-peer', 't10', 'hello from v10', '{}', 'pending', 1100, NULL)",
            [],
        )
        .unwrap();
    }

    let mut upgraded = SqliteStore::open(&v10_path, 5_000, SqliteSynchronous::Full).unwrap();
    let drained = upgraded
        .drain_unread(&sid("v10-peer"), ts(2_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].body, "hello from v10");
    assert_eq!(drained[0].unread_alert_at, None);

    // Out-of-order: v1..v10 + v13 already applied; opening applies missing v11, v12, v14, v15 cleanly.
    let ooo_path = dir.path().join("out_of_order.sqlite3");
    {
        let conn = Connection::open(&ooo_path).unwrap();
        for &(version, sql) in &MIGRATIONS[..10] {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
                params![version],
            )
            .unwrap();
        }
        let (v13, v13_sql) = MIGRATIONS[12];
        assert_eq!(v13, 13);
        conn.execute_batch(v13_sql).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
            params![v13],
        )
        .unwrap();
    }
    let ooo_store = SqliteStore::open(&ooo_path, 5_000, SqliteSynchronous::Full).unwrap();
    let expected_versions: Vec<i64> = MIGRATIONS.iter().map(|(v, _)| *v).collect();
    let applied: Vec<i64> = ooo_store
        .conn
        .prepare("SELECT version FROM schema_migrations ORDER BY version ASC")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(applied, expected_versions);
}

#[test]
fn sqlite_rebuild_migration_preserves_sqlite_sequence_across_deleted_tail_rows() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("v2_seq.sqlite3");
    {
        let conn = Connection::open(&db_path).unwrap();
        for &(version, sql) in &MIGRATIONS[..2] {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
                params![version],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO sessions (session_id, vendor, workspace, description, supports_claude_channel, registered_at_ms, last_seen_at_ms, session_secret)
             VALUES ('peer', 'codex', '/repo', NULL, 0, 1000, 1000, 'sec-peer')",
            [],
        )
        .unwrap();
        for i in 1..=5 {
            conn.execute(
                "INSERT INTO messages (from_session, to_session, thread_id, body, metadata_json, delivery_state, created_at_ms)
                 VALUES ('sender', 'peer', NULL, ?1, '{}', 'pending', 1100)",
                params![format!("msg-{i}")],
            )
            .unwrap();
        }
        // Delete the tail rows so MAX(id) < sqlite_sequence.seq before migration 0003 rebuilds `messages`.
        conn.execute("DELETE FROM messages WHERE id >= 3", [])
            .unwrap();
    }

    let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let sent = store
        .send_message(SendMessageInput {
            from_session: sid("peer"),
            to_session: sid("peer"),
            thread_id: None,
            idempotency_key: None,
            body: "after rebuild".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(2_000),
        })
        .unwrap();
    assert!(
        sent.message.id.as_i64() > 5,
        "expected new message id > 5 after rebuild migration, got {}",
        sent.message.id.as_i64()
    );
}

#[test]
fn sqlite_busy_multi_connection_contention_returns_busy_then_succeeds() {
    use crate::storage::StorageError;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("busy.sqlite3");

    let mut store = SqliteStore::open(&db_path, 50, SqliteSynchronous::Full).unwrap();
    let blocker = Connection::open(&db_path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let busy_err = store
        .register(RegisterInput {
            session_id: sid("contended"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-contended").unwrap(),
            has_active_listener: false,
            session_ttl_seconds: 300,
            static_identity: None,
            now: ts(1_000),
        })
        .unwrap_err();
    assert!(
        matches!(
            busy_err,
            StorageError::Sqlite(rusqlite::Error::SqliteFailure(err, _))
                if err.code == rusqlite::ErrorCode::DatabaseBusy
        ),
        "expected SQLITE_BUSY error, got: {busy_err:?}"
    );

    blocker.execute_batch("ROLLBACK;").unwrap();
    store
        .register(RegisterInput {
            session_id: sid("contended"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-contended").unwrap(),
            has_active_listener: false,
            session_ttl_seconds: 300,
            static_identity: None,
            now: ts(1_000),
        })
        .unwrap();
}

#[test]
fn sqlite_prune_expired_preserves_static_identities_and_their_message_history() {
    use crate::core::StaticIdentityPolicy;
    use std::collections::BTreeSet;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("prune_static.sqlite3");

    {
        let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
        let static_policy = StaticIdentityPolicy {
            secret: SessionSecret::parse("sec-static-bot").unwrap(),
            allow_takeover: true,
            dormant_seed: false,
        };
        // 1. Registered static identity (with a normal harness vendor).
        store
            .register(RegisterInput {
                session_id: sid("static-bot"),
                vendor: ClientVendor::Known(Harness::ClaudeCode),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: Some(SessionSecret::parse("sec-static-bot").unwrap()),
                generated_secret: SessionSecret::parse("sec-static-bot").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 30,
                static_identity: Some(static_policy),
                now: ts(1_000),
            })
            .unwrap();
        // 2. Dormant seeded static identity (`vendor = "static"`).
        store
            .register(RegisterInput {
                session_id: sid("dormant-bot"),
                vendor: ClientVendor::parse("static").unwrap(),
                workspace: "/".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-dormant").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 30,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();
        // 3. Ephemeral stale session (should be pruned).
        store
            .register(RegisterInput {
                session_id: sid("ephemeral-stale"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("sec-ephem").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 30,
                static_identity: None,
                now: ts(1_000),
            })
            .unwrap();

        for (target, body) in [
            ("static-bot", "keep for static-bot"),
            ("dormant-bot", "keep for dormant-bot"),
            ("ephemeral-stale", "cascade with ephemeral"),
        ] {
            store
                .send_message(SendMessageInput {
                    from_session: sid("static-bot"),
                    to_session: sid(target),
                    thread_id: None,
                    idempotency_key: None,
                    body: body.to_owned(),
                    metadata: BTreeMap::new(),
                    require_ack: false,
                    ack_timeout_seconds: None,
                    unread_alert_at: None,
                    now: ts(1_500),
                })
                .unwrap();
        }

        // Only `ephemeral-stale` is pruned; both static identities & their messages survive.
        let removed = store.prune_expired(ts(60_000), 30).unwrap();
        assert_eq!(removed, 1);
        assert!(
            store
                .get_session(&sid("ephemeral-stale"))
                .unwrap()
                .is_none()
        );
        assert!(store.get_session(&sid("static-bot")).unwrap().is_some());
        assert!(store.get_session(&sid("dormant-bot")).unwrap().is_some());
    }

    // Reopen with configured protected static identities and prune again: history still survives.
    let mut reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full)
        .unwrap()
        .with_protected_sessions(BTreeSet::from([sid("static-bot")]));
    assert_eq!(reopened.prune_expired(ts(120_000), 30).unwrap(), 0);

    let static_msgs = reopened
        .drain_unread(&sid("static-bot"), ts(120_100), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(static_msgs.len(), 1);
    assert_eq!(static_msgs[0].body, "keep for static-bot");

    let dormant_msgs = reopened
        .drain_unread(&sid("dormant-bot"), ts(120_100), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(dormant_msgs.len(), 1);
    assert_eq!(dormant_msgs[0].body, "keep for dormant-bot");
}

#[test]
fn sqlite_migration_0015_to_0016_adds_unread_surfaced_columns_and_partial_index() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("upgrade_15_to_16.sqlite3");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )
        .unwrap();
        for &(version, sql) in &MIGRATIONS[..15] {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
                params![version],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO sessions (session_id, vendor, workspace, description, supports_claude_channel, mode, registered_at_ms, last_seen_at_ms, session_secret, metadata_json, session_epoch)
             VALUES ('legacy-15', 'codex', '/repo/15', NULL, 0, 'listen', 1000, 1000, 'sec-15', '{}', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (from_session, to_session, thread_id, body, metadata_json, delivery_state, created_at_ms, delivered_at_ms)
             VALUES ('sender-15', 'legacy-15', 't15', 'pre-0016 message', '{}', 'pending', 1100, NULL)",
            [],
        )
        .unwrap();
    }

    let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let msg = store
        .get_message(&sid("sender-15"), crate::core::MessageId::new(1).unwrap())
        .unwrap();
    assert_eq!(msg.body, "pre-0016 message");
    assert_eq!(msg.unread_surfaced_at, None);
    assert_eq!(msg.unread_resolved_notified_at, None);

    let index_exists: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_messages_pending_unread_resolutions'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(index_exists, 1);

    // Newly surfaced message resolves once across reopen.
    assert_eq!(
        store
            .mark_outbound_unread_surfaced(&sid("sender-15"), &[msg.id], ts(2_000))
            .unwrap(),
        1
    );
    store
        .drain_unread(&sid("legacy-15"), ts(5_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    drop(store);

    let mut reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    let resolved = reopened
        .claim_resolved_outbound_unreads(&sid("sender-15"), ts(6_000))
        .unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].message_id, msg.id);
    assert_eq!(resolved[0].waited_seconds, Some(3));
    assert!(
        reopened
            .claim_resolved_outbound_unreads(&sid("sender-15"), ts(7_000))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn sqlite_migration_0001_to_0017_preserves_rows_0016_columns_indexes_sequence_and_atomicity() {
    use crate::core::{
        AckState, DeliveryState, DomainError, EnqueueFederatedSendInput, EnvelopeId, MessageId,
        NodeId,
    };
    use crate::storage::StorageError;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("upgrade_1_to_17.sqlite3");

    // 1. Apply migrations 0001 through 0016 and populate every prior column plus deleted tail rows.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at_ms INTEGER NOT NULL
            );",
        )
        .unwrap();
        for &(version, sql) in MIGRATIONS.iter().filter(|&&(v, _)| v <= 16) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?1, 100)",
                params![version],
            )
            .unwrap();
        }
        for (id, sec) in [("hank", "sec-h"), ("agnes", "sec-a")] {
            conn.execute(
                "INSERT INTO sessions (
                    session_id, vendor, workspace, description, supports_claude_channel, mode,
                    registered_at_ms, last_seen_at_ms, exited_at_ms, session_secret,
                    conversation_id, metadata_json, session_epoch
                 ) VALUES (?1, 'codex', '/repo/fed', 'peer', 1, 'listen', 1000, 2000, NULL, ?2, 'conv-1', '{\"k\":\"v\"}', 2)",
                params![id, sec],
            )
            .unwrap();
        }
        // Populate all 0001..0016 columns (including 0016 unread_surfaced_at_ms & unread_resolved_notified_at_ms).
        conn.execute(
            "INSERT INTO messages (
                from_session, to_session, thread_id, idempotency_key, body, metadata_json,
                delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
                ack_state, ack_updated_at_ms, ack_note,
                require_ack, ack_timeout_seconds, ack_deadline_at_ms, delivery_attempts,
                unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms,
                unread_surfaced_at_ms, unread_resolved_notified_at_ms
             ) VALUES
                (
                    'hank', 'agnes', 't-deliv', 'idem-1', 'delivered with 0016 cols', '{\"p\":\"1\"}',
                    'delivered', 1100, 1500, NULL,
                    'started', 1600, 'in progress',
                    1, 30, 31600, 2,
                    5100, 5200, 32000,
                    5200, 5900
                ),
                (
                    'hank', 'agnes', 't-pend', 'idem-2', 'pending surfaced row', '{}',
                    'pending', 2000, NULL, NULL,
                    'unacked', NULL, NULL,
                    0, NULL, NULL, 0,
                    8000, NULL, NULL,
                    6000, NULL
                ),
                (
                    'hank', 'agnes', 't-tail-del', NULL, 'tail row 3', '{}',
                    'pending', 2100, NULL, NULL,
                    'unacked', NULL, NULL,
                    0, NULL, NULL, 0,
                    NULL, NULL, NULL,
                    NULL, NULL
                ),
                (
                    'hank', 'agnes', 't-tail-del', NULL, 'tail row 4', '{}',
                    'pending', 2200, NULL, NULL,
                    'unacked', NULL, NULL,
                    0, NULL, NULL, 0,
                    NULL, NULL, NULL,
                    NULL, NULL
                )",
            [],
        )
        .unwrap();
        // Delete rows 3 and 4 so MAX(id) = 2 < sqlite_sequence.seq = 4 prior to rebuild in 0017.
        conn.execute("DELETE FROM messages WHERE id >= 3", [])
            .unwrap();
    }

    // 2. Open with SqliteStore::open -> runs migration 0017 cleanly.
    let (fed_msg_id, fed_outbox_id) = {
        let mut store = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();

        let versions: Vec<i64> = store
            .conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version ASC")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let expected_versions: Vec<i64> = MIGRATIONS.iter().map(|(v, _)| *v).collect();
        assert_eq!(versions, expected_versions);

        // Verify all prior rows + 0016 columns survived verbatim and new federation cols are None.
        let m1 = store
            .get_message(&sid("hank"), MessageId::new(1).unwrap())
            .unwrap();
        assert_eq!(m1.body, "delivered with 0016 cols");
        assert_eq!(
            m1.idempotency_key.as_ref().map(|k| k.as_str()),
            Some("idem-1")
        );
        assert_eq!(m1.status, DeliveryStatus::Delivered { at: ts(1_500) });
        assert_eq!(m1.ack_state, AckState::Started);
        assert_eq!(m1.ack_updated_at_ms, Some(ts(1_600)));
        assert_eq!(m1.ack_note.as_deref(), Some("in progress"));
        assert!(m1.require_ack);
        assert_eq!(m1.ack_timeout_seconds, Some(30));
        assert_eq!(m1.ack_deadline_at_ms, Some(ts(31_600)));
        assert_eq!(m1.delivery_attempts, 2);
        assert_eq!(m1.unread_alert_at, Some(ts(5_100)));
        assert_eq!(m1.unread_alert_sent_at, Some(ts(5_200)));
        assert_eq!(m1.ack_expiry_alert_sent_at, Some(ts(32_000)));
        assert_eq!(m1.unread_surfaced_at, Some(ts(5_200)));
        assert_eq!(m1.unread_resolved_notified_at, Some(ts(5_900)));
        assert_eq!(m1.origin_node, None);
        assert_eq!(m1.origin_message_id, None);
        assert_eq!(m1.envelope_id, None);

        let m2 = store
            .get_message(&sid("hank"), MessageId::new(2).unwrap())
            .unwrap();
        assert_eq!(m2.unread_surfaced_at, Some(ts(6_000)));
        assert_eq!(m2.unread_resolved_notified_at, None);

        // Verify EVERY prior index on `messages` AND all new `0017` indexes exist.
        let msg_indexes: Vec<String> = store
            .conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'messages'",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for expected in [
            "idx_messages_target_state_id",
            "idx_messages_sender_idempotency",
            "idx_messages_from_id",
            "idx_messages_to_id",
            "idx_messages_created_at",
            "idx_messages_state_from_created",
            "idx_messages_state_to_created",
            "idx_messages_due_unread_alerts",
            "idx_messages_ack_lease_expiry",
            "idx_messages_due_ack_expiry_alerts",
            "idx_messages_pending_unread_resolutions",
            "idx_messages_origin_envelope",
        ] {
            assert!(
                msg_indexes.iter().any(|name| name == expected),
                "missing expected messages index {expected}; found {msg_indexes:?}"
            );
        }

        let outbox_indexes: Vec<String> = store
            .conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'federation_outbox'",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for expected in [
            "idx_federation_outbox_claim",
            "idx_federation_outbox_pending_due",
            "idx_federation_outbox_relay_pull",
            "idx_federation_outbox_local_message",
            "idx_federation_outbox_dedup",
        ] {
            assert!(
                outbox_indexes.iter().any(|name| name == expected),
                "missing expected federation_outbox index {expected}; found {outbox_indexes:?}"
            );
        }

        // Verify the `to_session` foreign key was dropped while local send still checks sessions.
        let fk_count: usize = store
            .conn
            .prepare("PRAGMA foreign_key_list(messages)")
            .unwrap()
            .query_map([], |row| row.get::<_, i64>(0))
            .unwrap()
            .count();
        assert_eq!(
            fk_count, 0,
            "migration 0017 must drop the to_session foreign key on messages"
        );
        let unknown_local = store.send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("missing-local-peer"),
            thread_id: None,
            idempotency_key: None,
            body: "must still validate local target".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(7_000),
        });
        assert!(matches!(
            unknown_local,
            Err(StorageError::Domain(
                DomainError::UnknownTargetSession { .. }
            ))
        ));

        // Verify sqlite_sequence was preserved above deleted tail rows (seq was 4 -> next id >= 5).
        let env_1 = EnvelopeId::from_timestamp_and_counter(ts(7_100), 1).unwrap();
        let queued = store
            .enqueue_federated_send(EnqueueFederatedSendInput {
                from_session: sid("hank"),
                to_session: sid("agnes@laptop-2"),
                thread_id: Some("fed-1".to_owned()),
                idempotency_key: None,
                body: "outbound remote message".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: true,
                ack_timeout_seconds: Some(60),
                unread_alert_at: None,
                origin_node: NodeId::parse("laptop-1").unwrap(),
                target_node: NodeId::parse("laptop-2").unwrap(),
                next_hop_node: NodeId::parse("laptop-2").unwrap(),
                envelope_id: env_1,
                payload_json: r#"{"body":"outbound remote message"}"#.to_owned(),
                now: ts(7_100),
            })
            .unwrap();
        assert!(
            queued.message.id.as_i64() > 4,
            "expected preserved sqlite_sequence id > 4, got {}",
            queued.message.id.as_i64()
        );
        assert_eq!(queued.message.status.state(), DeliveryState::QueuedForPeer);
        assert_eq!(queued.message.ack_deadline_at_ms, None);

        // Verify CHECK constraints on messages and federation_outbox reject invalid values.
        assert!(
            store
                .conn
                .execute(
                    "UPDATE messages SET delivery_state = 'bogus' WHERE id = 1",
                    []
                )
                .is_err()
        );
        assert!(
            store
                .conn
                .execute("UPDATE messages SET origin_message_id = 0 WHERE id = 1", [])
                .is_err()
        );
        assert!(
            store
                .conn
                .execute(
                    "UPDATE federation_outbox SET state = 'bogus' WHERE id = ?1",
                    params![queued.outbox.id.as_i64()]
                )
                .is_err()
        );
        assert!(
            store
                .conn
                .execute(
                    "UPDATE federation_outbox SET envelope_kind = 'bogus' WHERE id = ?1",
                    params![queued.outbox.id.as_i64()]
                )
                .is_err()
        );
        assert!(
            store
                .conn
                .execute(
                    "UPDATE federation_outbox SET attempts = -1 WHERE id = ?1",
                    params![queued.outbox.id.as_i64()]
                )
                .is_err()
        );

        // Verify atomic rollback of `enqueue_federated_send` when outbox insert fails.
        store
            .conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_outbox_insert
                 BEFORE INSERT ON federation_outbox
                 BEGIN
                     SELECT RAISE(ABORT, 'injected outbox failure');
                 END;",
            )
            .unwrap();
        let before_msg_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        let env_fail = EnvelopeId::from_timestamp_and_counter(ts(7_200), 2).unwrap();
        let fail_res = store.enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: None,
            idempotency_key: None,
            body: "must roll back".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            origin_node: NodeId::parse("laptop-1").unwrap(),
            target_node: NodeId::parse("laptop-2").unwrap(),
            next_hop_node: NodeId::parse("laptop-2").unwrap(),
            envelope_id: env_fail,
            payload_json: r#"{"body":"must roll back"}"#.to_owned(),
            now: ts(7_200),
        });
        assert!(matches!(fail_res, Err(StorageError::Sqlite(_))));
        let after_msg_count: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            before_msg_count, after_msg_count,
            "failed federation_outbox insert must roll back the paired messages row"
        );

        (queued.message.id, queued.outbox.id)
    };

    // 3. Reopen database and confirm idempotent migrations + durability of queued message & outbox.
    let mut reopened = SqliteStore::open(&db_path, 5_000, SqliteSynchronous::Full).unwrap();
    reopened.migrate().unwrap();
    let reloaded_msg = reopened.get_message(&sid("hank"), fed_msg_id).unwrap();
    assert_eq!(reloaded_msg.status, DeliveryStatus::QueuedForPeer);
    let reloaded_outbox = reopened.get_outbox_entry(fed_outbox_id).unwrap().unwrap();
    assert_eq!(reloaded_outbox.local_message_id, Some(fed_msg_id));
}

#[test]
fn sqlite_explain_federation_queries_use_indexes_without_table_scan_or_temp_sort() {
    use crate::core::{
        EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput, EnvelopeId, FederationEnvelopeKind,
        NodeId,
    };

    use super::federation::{
        SQL_CLAIM_DUE_OUTBOX_ALL, SQL_CLAIM_DUE_OUTBOX_FOR_HOP, SQL_PULL_RELAY_ENVELOPES,
        SQL_SELECT_OUTBOX_BY_DEDUP,
    };
    use super::messages::SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE;

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .register(RegisterInput {
            session_id: sid("hank"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-hank").unwrap(),
            has_active_listener: false,
            session_ttl_seconds: 3_600,
            static_identity: None,
            now: ts(1_000),
        })
        .unwrap();

    for i in 0..40_u64 {
        let now = ts(1_000 + i64::try_from(i).unwrap() * 100);
        let env_id = EnvelopeId::from_timestamp_and_counter(now, i + 1).unwrap();
        let target = if i % 2 == 0 { "laptop-2" } else { "laptop-3" };
        store
            .enqueue_federated_send(EnqueueFederatedSendInput {
                from_session: sid("hank"),
                to_session: sid(&format!("agnes@{target}")),
                thread_id: None,
                idempotency_key: None,
                body: format!("msg-{i}"),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                origin_node: NodeId::parse("laptop-1").unwrap(),
                target_node: NodeId::parse(target).unwrap(),
                next_hop_node: NodeId::parse(target).unwrap(),
                envelope_id: env_id,
                payload_json: r#"{"kind":"message"}"#.to_owned(),
                now,
            })
            .unwrap();

        let relay_env = EnvelopeId::from_timestamp_and_counter(now, 1_000 + i).unwrap();
        store
            .enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
                envelope_kind: FederationEnvelopeKind::Message,
                target_node: NodeId::parse(target).unwrap(),
                next_hop_node: NodeId::parse(target).unwrap(),
                origin_node: NodeId::parse("laptop-1").unwrap(),
                origin_message_id: None,
                envelope_id: relay_env,
                payload_json: r#"{"kind":"message"}"#.to_owned(),
                now,
            })
            .unwrap();
    }
    store.conn.execute_batch("ANALYZE;").unwrap();

    let run_explain = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> String {
        let explain_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = store.conn.prepare(&explain_sql).unwrap();
        stmt.query_map(params, |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n")
    };

    let sample_env = EnvelopeId::from_timestamp_and_counter(ts(1_000), 1).unwrap();

    let claim_hop_plan = run_explain(
        SQL_CLAIM_DUE_OUTBOX_FOR_HOP,
        &[&"laptop-2", &10_000_i64, &10_i64],
    );
    assert!(
        claim_hop_plan.contains("idx_federation_outbox_claim"),
        "claim_due_outbox_entries (per hop) must use idx_federation_outbox_claim; plan:\n{claim_hop_plan}"
    );
    assert!(
        !claim_hop_plan.to_ascii_uppercase().contains("SCAN "),
        "claim_due_outbox_entries (per hop) must not table-scan; plan:\n{claim_hop_plan}"
    );
    assert!(
        !claim_hop_plan
            .to_ascii_uppercase()
            .contains("USE TEMP B-TREE FOR ORDER BY"),
        "claim_due_outbox_entries (per hop) must not temp-sort; plan:\n{claim_hop_plan}"
    );

    let claim_all_plan = run_explain(SQL_CLAIM_DUE_OUTBOX_ALL, &[&10_000_i64, &10_i64]);
    assert!(
        claim_all_plan.contains("idx_federation_outbox_pending_due"),
        "claim_due_outbox_entries (all peers) must use idx_federation_outbox_pending_due; plan:\n{claim_all_plan}"
    );
    assert!(
        !claim_all_plan.to_ascii_uppercase().contains("SCAN "),
        "claim_due_outbox_entries (all peers) must not table-scan; plan:\n{claim_all_plan}"
    );
    assert!(
        !claim_all_plan
            .to_ascii_uppercase()
            .contains("USE TEMP B-TREE FOR ORDER BY"),
        "claim_due_outbox_entries (all peers) must not temp-sort; plan:\n{claim_all_plan}"
    );

    let ingest_plan = run_explain(
        SQL_SELECT_MESSAGE_BY_ORIGIN_ENVELOPE,
        &[&"laptop-1", &sample_env.as_str()],
    );
    assert!(
        ingest_plan.contains("idx_messages_origin_envelope"),
        "ingest lookup must use idx_messages_origin_envelope; plan:\n{ingest_plan}"
    );
    assert!(
        !ingest_plan.to_ascii_uppercase().contains("SCAN "),
        "ingest lookup must not table-scan; plan:\n{ingest_plan}"
    );

    let dedup_plan = run_explain(
        SQL_SELECT_OUTBOX_BY_DEDUP,
        &[&"laptop-1", &sample_env.as_str(), &"message", &"laptop-2"],
    );
    assert!(
        dedup_plan.contains("idx_federation_outbox_dedup"),
        "relay dedup lookup must use idx_federation_outbox_dedup; plan:\n{dedup_plan}"
    );
    assert!(
        !dedup_plan.to_ascii_uppercase().contains("SCAN "),
        "relay dedup lookup must not table-scan; plan:\n{dedup_plan}"
    );

    let pull_plan = run_explain(
        SQL_PULL_RELAY_ENVELOPES,
        &[&"laptop-2", &Option::<i64>::None, &10_i64],
    );
    assert!(
        pull_plan.contains("idx_federation_outbox_relay_pull"),
        "pull_relay_envelopes must use idx_federation_outbox_relay_pull; plan:\n{pull_plan}"
    );
    assert!(
        !pull_plan.to_ascii_uppercase().contains("SCAN "),
        "pull_relay_envelopes must not table-scan; plan:\n{pull_plan}"
    );
    assert!(
        !pull_plan
            .to_ascii_uppercase()
            .contains("USE TEMP B-TREE FOR ORDER BY"),
        "pull_relay_envelopes must not temp-sort; plan:\n{pull_plan}"
    );
}
