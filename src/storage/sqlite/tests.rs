#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use rusqlite::{Connection, params};
use tempfile::tempdir;

use crate::config::{FlagOverrides, SqliteSynchronous, load_config, load_shipped_defaults};
use crate::core::{
    ClientVendor, DeliveryState, DeliveryStatus, DomainError, Harness, RegisterInput, RegisterMode,
    SendMessageInput, SessionId, SessionSecret, TimestampMs,
};
use crate::storage::{BrokerStore, StorageError};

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

    let delivered = reopened.drain_unread(&sid("agy-1"), ts(2_500)).unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].body, "hello across restart");
    assert_eq!(delivered[0].thread_id.as_deref(), Some("thread-42"));
    assert_eq!(
        delivered[0].metadata.get("priority").map(String::as_str),
        Some("high")
    );

    let second_drain = reopened.drain_unread(&sid("agy-1"), ts(2_600)).unwrap();
    assert!(second_drain.is_empty());
}

#[test]
fn sqlite_revoke_message_preserves_audit_row_and_blocks_delivery() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("revoke.sqlite3");
    let mut store = SqliteStore::open(&db_path, 5000, SqliteSynchronous::Full).unwrap();

    store
        .register(RegisterInput {
            session_id: sid("sender"),
            vendor: ClientVendor::Known(Harness::Antigravity),
            workspace: "/repo".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-sender").unwrap(),
            has_active_listener: false,
            session_ttl_seconds: 3600,
            static_identity: None,
            now: ts(1_000),
        })
        .unwrap();
    store
        .register(RegisterInput {
            session_id: sid("receiver"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-receiver").unwrap(),
            has_active_listener: false,
            session_ttl_seconds: 3600,
            static_identity: None,
            now: ts(1_000),
        })
        .unwrap();

    let pending = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: Some("Cancel me".to_owned()),
            idempotency_key: None,
            body: "oops wrong peer".to_owned(),
            metadata: BTreeMap::new(),
            now: ts(1_100),
        })
        .unwrap()
        .message;
    let kept = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: None,
            idempotency_key: None,
            body: "keep this".to_owned(),
            metadata: BTreeMap::new(),
            now: ts(1_200),
        })
        .unwrap()
        .message;

    // Unauthorized revocation by recipient fails.
    let unauth = store
        .revoke_message(&sid("receiver"), pending.id, ts(1_250))
        .unwrap_err();
    assert!(matches!(
        unauth,
        StorageError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    // Authorized revocation succeeds.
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

    // Only the non-revoked message is counted as unread and delivered.
    let peers = store.list_sessions(ts(1_400), 3600).unwrap();
    let receiver = peers
        .iter()
        .find(|p| p.session_id == sid("receiver"))
        .unwrap();
    assert_eq!(receiver.unread_count, 1);

    let delivered = store.drain_unread(&sid("receiver"), ts(1_500)).unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].id, kept.id);

    // Already-delivered message cannot be revoked.
    let delivered_err = store
        .revoke_message(&sid("sender"), kept.id, ts(1_600))
        .unwrap_err();
    assert!(matches!(
        delivered_err,
        StorageError::Domain(DomainError::MessageNotRevocable {
            state: DeliveryState::Delivered,
            ..
        })
    ));
}

#[test]
fn sqlite_reclaims_expired_session_and_rotates_secret_while_blocking_live_duplicates() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("reclaim.sqlite3");
    let mut store = SqliteStore::open(&db_path, 5000, SqliteSynchronous::Full).unwrap();

    let first = store
        .register(RegisterInput {
            session_id: sid("reclaim-me"),
            vendor: ClientVendor::Known(Harness::Antigravity),
            workspace: "/repo/old".to_owned(),
            description: Some("original".to_owned()),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-old").unwrap(),
            has_active_listener: false,
            session_ttl_seconds: 60,
            static_identity: None,
            now: ts(1_000),
        })
        .unwrap();
    assert!(first.created);

    // Enqueue a pending message to verify reclaim keeps historical messages intact.
    store
        .send_message(SendMessageInput {
            from_session: sid("peer"),
            to_session: sid("reclaim-me"),
            thread_id: Some("Audit".to_owned()),
            idempotency_key: None,
            body: "pending before expiry".to_owned(),
            metadata: BTreeMap::new(),
            now: ts(2_000),
        })
        .unwrap();

    // Live session (within TTL) rejects duplicate registration without matching secret.
    let live_err = store
        .register(RegisterInput {
            session_id: sid("reclaim-me"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/new".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-new").unwrap(),
            has_active_listener: false,
            session_ttl_seconds: 60,
            static_identity: None,
            now: ts(61_000),
        })
        .unwrap_err();
    assert!(matches!(
        live_err,
        StorageError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    // Past TTL with an active listener still rejects duplicate registration.
    let listener_err = store
        .register(RegisterInput {
            session_id: sid("reclaim-me"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/new".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-new").unwrap(),
            has_active_listener: true,
            session_ttl_seconds: 60,
            static_identity: None,
            now: ts(120_000),
        })
        .unwrap_err();
    assert!(matches!(
        listener_err,
        StorageError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    // Past TTL with no active listener reclaims the row and rotates session_secret in SQLite.
    let reclaimed = store
        .register(RegisterInput {
            session_id: sid("reclaim-me"),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/new".to_owned(),
            description: Some("fresh owner".to_owned()),
            supports_claude_channel: true,
            mode: RegisterMode::OnDemand,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("sec-new").unwrap(),
            has_active_listener: false,
            session_ttl_seconds: 60,
            static_identity: None,
            now: ts(61_001),
        })
        .unwrap();
    assert!(reclaimed.created);
    assert_eq!(reclaimed.session_secret.as_str(), "sec-new");
    assert_eq!(reclaimed.session.registered_at, ts(61_001));
    assert_eq!(reclaimed.session.last_seen_at, ts(61_001));
    assert_eq!(
        reclaimed.session.vendor,
        ClientVendor::Known(Harness::Codex)
    );
    assert_eq!(reclaimed.session.workspace, "/repo/new");
    assert_eq!(
        reclaimed.session.description.as_deref(),
        Some("fresh owner")
    );
    assert!(reclaimed.session.supports_claude_channel);
    assert_eq!(reclaimed.session.mode, RegisterMode::OnDemand);

    // Persisted secret is rotated: old secret fails, new secret succeeds.
    assert!(
        !store
            .verify_session_secret(
                &sid("reclaim-me"),
                &SessionSecret::parse("sec-old").unwrap()
            )
            .unwrap()
    );
    assert!(
        store
            .verify_session_secret(
                &sid("reclaim-me"),
                &SessionSecret::parse("sec-new").unwrap()
            )
            .unwrap()
    );

    let persisted = store.get_session(&sid("reclaim-me")).unwrap().unwrap();
    assert_eq!(persisted.registered_at, ts(61_001));
    assert_eq!(persisted.last_seen_at, ts(61_001));
    assert_eq!(persisted.vendor, ClientVendor::Known(Harness::Codex));

    // Historical pending message remains intact and drainable.
    let peers = store.list_sessions(ts(61_002), 60).unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].unread_count, 1);
    let drained = store.drain_unread(&sid("reclaim-me"), ts(61_003)).unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].body, "pending before expiry");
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
    let drained = upgraded.drain_unread(&sid("legacy-peer"), ts(900)).unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].body, "survives upgrade");
    assert_eq!(drained[0].status, DeliveryStatus::Delivered { at: ts(900) });

    // 3. Legacy v2, v3, v6, and v7 databases upgrade cleanly without re-running earlier DDL.
    for stop_at in [2_usize, 3_usize, 6_usize, 7_usize] {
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

    let mut store = SqliteStore::open(
        std::path::Path::new(":memory:"),
        5000,
        SqliteSynchronous::Full,
    )
    .unwrap();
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
            updated_at_ms: t1,
        })
        .unwrap();
    let loaded = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(loaded.mcp_session_id, mcp_id);
    assert_eq!(loaded.bound_session_id, None);

    let bound = SessionId::parse("agy-peer").unwrap();
    store.bind_mcp_session(mcp_id, &bound, t2).unwrap();
    let loaded_bound = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(loaded_bound.bound_session_id, Some(bound.clone()));

    // Re-saving initialize params with bound_session_id=None must preserve the existing binding.
    store
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: mcp_id.to_owned(),
            initialize_params_json: r#"{"protocolVersion":"2025-06-18"}"#.to_owned(),
            bound_session_id: None,
            updated_at_ms: t3,
        })
        .unwrap();
    let reloaded = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(reloaded.bound_session_id, Some(bound));
    assert_eq!(
        reloaded.initialize_params_json,
        r#"{"protocolVersion":"2025-06-18"}"#
    );

    store.delete_mcp_session(mcp_id).unwrap();
    assert!(store.load_mcp_session(mcp_id).unwrap().is_none());
}

#[test]
fn sqlite_and_memory_clean_exit_reclaim_parity_preserves_unread_messages() {
    use crate::storage::InMemoryStore;
    use std::path::Path;

    let mut mem = InMemoryStore::new();
    let mut sql = SqliteStore::open(Path::new(":memory:"), 5000, SqliteSynchronous::Full).unwrap();

    let sender_id = SessionId::parse("sender").unwrap();
    let worker_id = SessionId::parse("worker").unwrap();
    let old_secret = SessionSecret::parse("secret-old").unwrap();
    let new_secret = SessionSecret::parse("secret-new").unwrap();

    for store in [&mut mem as &mut dyn BrokerStore, &mut sql] {
        store
            .register(RegisterInput {
                session_id: sender_id.clone(),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: SessionSecret::parse("secret-sender").unwrap(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: TimestampMs::new(1_000).unwrap(),
            })
            .unwrap();
        store
            .register(RegisterInput {
                session_id: worker_id.clone(),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/old".to_owned(),
                description: Some("initial".to_owned()),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: old_secret.clone(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: TimestampMs::new(1_000).unwrap(),
            })
            .unwrap();
        store
            .send_message(SendMessageInput {
                from_session: sender_id.clone(),
                to_session: worker_id.clone(),
                thread_id: Some("reclaim".to_owned()),
                idempotency_key: None,
                body: "queued before clean exit".to_owned(),
                metadata: BTreeMap::new(),
                now: TimestampMs::new(1_100).unwrap(),
            })
            .unwrap();

        assert!(
            store
                .mark_session_exited(&worker_id, TimestampMs::new(1_200).unwrap())
                .unwrap()
        );
        assert_eq!(
            store.get_session(&worker_id).unwrap().unwrap().exited_at,
            Some(TimestampMs::new(1_200).unwrap())
        );

        let listed_after_exit = store
            .list_sessions(TimestampMs::new(1_300).unwrap(), 3_600)
            .unwrap();
        assert_eq!(listed_after_exit.len(), 1);
        assert_eq!(listed_after_exit[0].session_id, sender_id);

        // Active listener still blocks unauthorized reclaim.
        let blocked = store.register(RegisterInput {
            session_id: worker_id.clone(),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/hijack".to_owned(),
            description: None,
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound: false,
            provided_secret: None,
            generated_secret: SessionSecret::parse("secret-hijack").unwrap(),
            has_active_listener: true,
            session_ttl_seconds: 3_600,
            static_identity: None,
            now: TimestampMs::new(1_350).unwrap(),
        });
        assert!(matches!(
            blocked,
            Err(StorageError::Domain(
                DomainError::UnauthorizedSession { .. }
            ))
        ));

        // Fresh register without prior secret reclaims immediately and rotates secret.
        let reclaimed = store
            .register(RegisterInput {
                session_id: worker_id.clone(),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/new".to_owned(),
                description: Some("reclaimed".to_owned()),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                caller_already_bound: false,
                provided_secret: None,
                generated_secret: new_secret.clone(),
                has_active_listener: false,
                session_ttl_seconds: 3_600,
                static_identity: None,
                now: TimestampMs::new(1_400).unwrap(),
            })
            .unwrap();
        assert!(reclaimed.created);
        assert_eq!(reclaimed.session_secret, new_secret);
        assert_eq!(reclaimed.session.exited_at, None);
        assert!(
            !store
                .verify_session_secret(&worker_id, &old_secret)
                .unwrap()
        );
        assert!(
            store
                .verify_session_secret(&worker_id, &new_secret)
                .unwrap()
        );

        let delivered = store
            .drain_unread(&worker_id, TimestampMs::new(1_500).unwrap())
            .unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].body, "queued before clean exit");
    }

    assert_eq!(
        mem.list_sessions(TimestampMs::new(1_600).unwrap(), 3_600)
            .unwrap(),
        sql.list_sessions(TimestampMs::new(1_600).unwrap(), 3_600)
            .unwrap()
    );
}

#[test]
fn sqlite_and_memory_drain_matching_reply_parity() {
    use crate::storage::InMemoryStore;
    use std::path::Path;

    let mut mem = InMemoryStore::new();
    let mut sql = SqliteStore::open(Path::new(":memory:"), 5000, SqliteSynchronous::Full).unwrap();

    let sender = sid("sender");
    let target = sid("target");
    let bystander = sid("bystander");

    for store in [&mut mem as &mut dyn BrokerStore, &mut sql] {
        for (id, secret) in [
            (&sender, "sec-sender"),
            (&target, "sec-target"),
            (&bystander, "sec-bystander"),
        ] {
            store
                .register(RegisterInput {
                    session_id: id.clone(),
                    vendor: ClientVendor::Known(Harness::Antigravity),
                    workspace: "/repo".to_owned(),
                    description: None,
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

        // 1. Old message from target before `since` (ts 1_500) must be ignored.
        store
            .send_message(SendMessageInput {
                from_session: target.clone(),
                to_session: sender.clone(),
                thread_id: Some("t1".to_owned()),
                idempotency_key: None,
                body: "too old".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_200),
            })
            .unwrap();
        // 2. Unrelated peer at >= since on same thread must be ignored.
        store
            .send_message(SendMessageInput {
                from_session: bystander.clone(),
                to_session: sender.clone(),
                thread_id: Some("t1".to_owned()),
                idempotency_key: None,
                body: "wrong peer".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_600),
            })
            .unwrap();
        // 3. Target on wrong thread must be ignored when thread_id is Some("t1").
        store
            .send_message(SendMessageInput {
                from_session: target.clone(),
                to_session: sender.clone(),
                thread_id: Some("t2".to_owned()),
                idempotency_key: None,
                body: "wrong thread".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_700),
            })
            .unwrap();
        // 4. Two matching replies from target on t1 at >= since: earliest must be claimed first.
        let expected_first = store
            .send_message(SendMessageInput {
                from_session: target.clone(),
                to_session: sender.clone(),
                thread_id: Some("t1".to_owned()),
                idempotency_key: None,
                body: "first matching reply".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_800),
            })
            .unwrap()
            .message;
        let expected_second = store
            .send_message(SendMessageInput {
                from_session: target.clone(),
                to_session: sender.clone(),
                thread_id: Some("t1".to_owned()),
                idempotency_key: None,
                body: "second matching reply".to_owned(),
                metadata: BTreeMap::new(),
                now: ts(1_900),
            })
            .unwrap()
            .message;

        // Claim matching reply on t1.
        let claimed = store
            .drain_matching_reply(&sender, &target, Some("t1"), ts(1_500), ts(2_000))
            .unwrap()
            .expect("earliest matching reply must be claimed");
        assert_eq!(claimed.id, expected_first.id);
        assert_eq!(claimed.body, "first matching reply");
        assert_eq!(claimed.status, DeliveryStatus::Delivered { at: ts(2_000) });

        // Sender heartbeat is refreshed.
        assert_eq!(
            store.get_session(&sender).unwrap().unwrap().last_seen_at,
            ts(2_000)
        );

        // Claiming with thread_id=None matches any thread from target >= since (picks "wrong thread" id 3).
        let unthreaded = store
            .drain_matching_reply(&sender, &target, None, ts(1_500), ts(2_100))
            .unwrap()
            .expect("unthreaded claim must pick earliest remaining message from target >= since");
        assert_eq!(unthreaded.body, "wrong thread");

        // Claiming remaining t1 reply picks expected_second.
        let second = store
            .drain_matching_reply(&sender, &target, Some("t1"), ts(1_500), ts(2_200))
            .unwrap()
            .expect("second matching reply must be claimed");
        assert_eq!(second.id, expected_second.id);

        // No further matching reply on t1.
        assert!(
            store
                .drain_matching_reply(&sender, &target, Some("t1"), ts(1_500), ts(2_300))
                .unwrap()
                .is_none()
        );

        // Remaining unclaimed messages ("too old" and "wrong peer") are still pending for drain_unread.
        let remaining = store.drain_unread(&sender, ts(2_400)).unwrap();
        let remaining_bodies: Vec<&str> = remaining.iter().map(|m| m.body.as_str()).collect();
        assert_eq!(remaining_bodies, vec!["too old", "wrong peer"]);
    }

    assert_eq!(
        mem.list_sessions(ts(2_500), 3_600).unwrap(),
        sql.list_sessions(ts(2_500), 3_600).unwrap()
    );
}

#[test]
fn sqlite_open_applies_configured_synchronous_pragma() {
    let dir = tempdir().unwrap();

    // Shipped default is `full` -> SQLite PRAGMA synchronous = 2 (FULL).
    let defaults = load_shipped_defaults().unwrap().config;
    assert_eq!(defaults.storage.synchronous, SqliteSynchronous::Full);
    let full_path = dir.path().join("full.sqlite3");
    let full_store = SqliteStore::open(
        &full_path,
        defaults.storage.busy_timeout_ms,
        defaults.storage.synchronous,
    )
    .unwrap();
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
    let normal_path = dir.path().join("normal.sqlite3");
    let normal_store = SqliteStore::open(
        &normal_path,
        normal_cfg.storage.busy_timeout_ms,
        normal_cfg.storage.synchronous,
    )
    .unwrap();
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

    let store = SqliteStore::open(
        std::path::Path::new(":memory:"),
        5_000,
        SqliteSynchronous::Full,
    )
    .unwrap();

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
