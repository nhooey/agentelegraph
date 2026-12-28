//! Generic `BrokerStore` contract test suite verifying behavioral parity across
//! `InMemoryStore` and WAL-mode in-memory `SqliteStore`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};

use crate::core::{
    AckMessageInput, AckRelayEnvelopesInput, AckState, AckStatus, AlertSuppressionReason,
    AlertSweepKind, ApplyDeliveryReceiptInput, ApplyDeliveryReceiptStatus, ApplyFederatedAckInput,
    ApplyFederatedAckStatus, ApplyRemoteRevokeRequestInput, ApplyRemoteRevokeStatus,
    BROKER_SYSTEM_SESSION_ID, ClaimOutboxEntriesInput, ClientVendor, DeliveryState, DeliveryStatus,
    DomainError, EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput, EnvelopeId,
    FederationEnvelopeKind, FederationOutboxState, Harness, IdempotencyKey,
    IngestFederatedMessageInput, MAX_ACK_NOTE_BYTES, MAX_HISTORY_LIMIT, MarkOutboxDeliveredInput,
    MarkOutboxFailedInput, MarkOutboxRetryInput, MessageFilter, MessageHistoryQuery, MessageId,
    NodeId, OutboxId, PullRelayEnvelopesInput, Query, QueryResponse, QuerySort, QueryView,
    RecipientStatus, ReconcileOriginRevokeInput, ReconcileOriginRevokeStatus, RedeliveryPolicy,
    RegisterInput, RegisterMode, RelayRevokeInput, RelayRevokeStatus, ReverseRevokeReplyConfig,
    ReverseSyncContext, RevokeMessageInput, SendMessageInput, SessionId, SessionSecret,
    SessionSelector, StaticIdentityPolicy, SummaryGroupBy, TimestampMs, is_ack_timeout_alert,
    is_unread_timeout_alert,
};

use super::sqlite::SqliteStore;
use super::{
    AlertSweepContext, BrokerStore, CallerAwarenessOrder, CallerAwarenessRequest, InMemoryStore,
    StorageError, StorageQueryContext, StoredMcpSession,
};

fn sid(raw: &str) -> SessionId {
    SessionId::parse(raw).unwrap()
}

fn sec(raw: &str) -> SessionSecret {
    SessionSecret::parse(raw).unwrap()
}

fn ts(ms: i64) -> TimestampMs {
    TimestampMs::new(ms).unwrap()
}

fn register_input(
    session_id: &str,
    vendor: Harness,
    secret: &str,
    now_ms: i64,
    ttl_seconds: u64,
) -> RegisterInput {
    RegisterInput {
        session_id: sid(session_id),
        vendor: ClientVendor::Known(vendor),
        workspace: "/repo/project".to_owned(),
        description: None,
        conversation_id: None,
        metadata: BTreeMap::new(),
        supports_claude_channel: false,
        mode: RegisterMode::Listen,
        caller_already_bound: false,
        provided_secret: None,
        generated_secret: sec(secret),
        has_active_listener: false,
        session_ttl_seconds: ttl_seconds,
        static_identity: None,
        now: ts(now_ms),
    }
}

/// Runs the complete `BrokerStore` behavioral contract against any backend factory.
pub(crate) fn run_broker_store_contract<S: BrokerStore>(make_store: fn() -> S) {
    contract_health_check(make_store);
    contract_register_validation_and_secret_verification(make_store);
    contract_vendor_canonicalization_parity(make_store);
    contract_session_conversation_id_and_metadata_parity(make_store);
    contract_register_refresh_and_expiry_reclaim(make_store);
    contract_static_identity_takeover_and_unauth_rejection(make_store);
    contract_mark_session_exited_and_reclaim(make_store);
    contract_list_sessions_ordering_ttl_and_unread_counts(make_store);
    contract_send_and_drain_unread_fifo(make_store);
    contract_send_messages_batch_atomicity_parity(make_store);
    contract_send_message_idempotency_keys(make_store);
    contract_list_messages_history_scoping_filters_and_non_destructive(make_store);
    contract_ack_message_and_get_message_parity(make_store);
    contract_ack_lease_expiry_and_bounded_redelivery_parity(make_store);
    contract_query_and_caller_awareness_parity(make_store);
    contract_drain_matching_reply(make_store);
    contract_revoke_message(make_store);
    contract_claim_due_unread_alerts_parity(make_store);
    contract_claim_and_enqueue_due_alerts_parity(make_store);
    contract_closed_loop_unread_resolution_parity(make_store);
    contract_federation_outbox_and_ingest_parity(make_store);
    contract_federated_revoke_and_reverse_sync_parity(make_store);
    contract_prune_expired(make_store);
    contract_prune_expired_preserves_protected_static_and_non_pruned_targets(make_store);
    contract_mcp_sessions_round_trip(make_store);
    contract_session_epoch_and_activity_refresh(make_store);
}

fn contract_health_check<S: BrokerStore>(make_store: fn() -> S) {
    let store = make_store();
    store.health_check().unwrap();
    assert!(store.get_session(&sid("missing")).unwrap().is_none());
    assert!(
        !store
            .verify_session_secret(&sid("missing"), &sec("any-secret"))
            .unwrap()
    );
}

fn contract_register_validation_and_secret_verification<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    // Reject empty and /nix/store workspaces.
    let empty_ws = store.register(RegisterInput {
        workspace: "   ".to_owned(),
        ..register_input("bad-empty", Harness::Codex, "sec-1", 1_000, 3_600)
    });
    assert!(matches!(
        empty_ws,
        Err(StorageError::Domain(DomainError::EmptyWorkspace))
    ));

    let nix_ws = store.register(RegisterInput {
        workspace: "/nix/store/abc123-pkg".to_owned(),
        ..register_input("bad-nix", Harness::Codex, "sec-1", 1_000, 3_600)
    });
    assert!(matches!(
        nix_ws,
        Err(StorageError::Domain(DomainError::NixStoreWorkspace { .. }))
    ));

    // Fresh registration normalizes workspace and blank description.
    let created = store
        .register(RegisterInput {
            workspace: "  /repo/app  ".to_owned(),
            description: Some("   ".to_owned()),
            supports_claude_channel: true,
            mode: RegisterMode::OnDemand,
            ..register_input("alpha", Harness::ClaudeCode, "sec-alpha", 1_000, 3_600)
        })
        .unwrap();
    assert!(created.created);
    assert_eq!(created.session_secret, sec("sec-alpha"));
    assert_eq!(created.session.workspace, "/repo/app");
    assert_eq!(created.session.description, None);
    assert!(created.session.supports_claude_channel);
    assert_eq!(created.session.mode, RegisterMode::OnDemand);
    assert_eq!(created.session.registered_at, ts(1_000));
    assert_eq!(created.session.last_seen_at, ts(1_000));
    assert_eq!(created.session.exited_at, None);

    let fetched = store.get_session(&sid("alpha")).unwrap().unwrap();
    assert_eq!(fetched, created.session);

    assert!(
        store
            .verify_session_secret(&sid("alpha"), &sec("sec-alpha"))
            .unwrap()
    );
    assert!(
        !store
            .verify_session_secret(&sid("alpha"), &sec("wrong-secret"))
            .unwrap()
    );
}

fn contract_register_refresh_and_expiry_reclaim<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    store
        .register(register_input(
            "peer",
            Harness::Antigravity,
            "sec-peer",
            1_000,
            60,
        ))
        .unwrap();
    store
        .register(register_input(
            "worker",
            Harness::Antigravity,
            "sec-old",
            1_000,
            60,
        ))
        .unwrap();

    // Enqueue a pending message before refresh/reclaim to verify durability.
    store
        .send_message(SendMessageInput {
            from_session: sid("peer"),
            to_session: sid("worker"),
            thread_id: Some("carryover".to_owned()),
            idempotency_key: None,
            body: "survives reclaim".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_500),
        })
        .unwrap();

    // Authorized refresh with matching secret preserves registered_at and secret.
    let refreshed_by_secret = store
        .register(RegisterInput {
            description: Some("updated via secret".to_owned()),
            provided_secret: Some(sec("sec-old")),
            generated_secret: sec("ignored-secret"),
            ..register_input("worker", Harness::Antigravity, "ignored-secret", 2_000, 60)
        })
        .unwrap();
    assert!(!refreshed_by_secret.created);
    assert_eq!(refreshed_by_secret.session_secret, sec("sec-old"));
    assert_eq!(refreshed_by_secret.session.registered_at, ts(1_000));
    assert_eq!(refreshed_by_secret.session.last_seen_at, ts(2_000));
    assert_eq!(
        refreshed_by_secret.session.description.as_deref(),
        Some("updated via secret")
    );

    // Authorized refresh by already-bound connection without provided_secret also preserves secret.
    let refreshed_by_bound = store
        .register(RegisterInput {
            description: Some("updated via bound".to_owned()),
            caller_already_bound: true,
            ..register_input("worker", Harness::Antigravity, "ignored-2", 3_000, 60)
        })
        .unwrap();
    assert!(!refreshed_by_bound.created);
    assert_eq!(refreshed_by_bound.session_secret, sec("sec-old"));
    assert_eq!(refreshed_by_bound.session.registered_at, ts(1_000));
    assert_eq!(refreshed_by_bound.session.last_seen_at, ts(3_000));

    // At exact TTL boundary (last_seen_at = 3_000, ttl = 60s -> 63_000), hijack is rejected.
    let at_boundary = store.register(register_input(
        "worker",
        Harness::Codex,
        "sec-hijack",
        63_000,
        60,
    ));
    assert!(matches!(
        at_boundary,
        Err(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // Past TTL with an active listener is still rejected.
    let with_listener = store.register(RegisterInput {
        has_active_listener: true,
        ..register_input("worker", Harness::Codex, "sec-hijack", 90_000, 60)
    });
    assert!(matches!(
        with_listener,
        Err(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // Past TTL without an active listener reclaims the session and rotates secret.
    let reclaimed = store
        .register(RegisterInput {
            workspace: "/repo/reclaimed".to_owned(),
            description: Some("new owner".to_owned()),
            supports_claude_channel: true,
            mode: RegisterMode::OnDemand,
            ..register_input("worker", Harness::Codex, "sec-new", 63_001, 60)
        })
        .unwrap();
    assert!(reclaimed.created);
    assert_eq!(reclaimed.session_secret, sec("sec-new"));
    assert_eq!(
        reclaimed.session.vendor,
        ClientVendor::Known(Harness::Codex)
    );
    assert_eq!(reclaimed.session.workspace, "/repo/reclaimed");
    assert_eq!(reclaimed.session.registered_at, ts(63_001));
    assert_eq!(reclaimed.session.last_seen_at, ts(63_001));
    assert_eq!(reclaimed.session.exited_at, None);

    assert!(
        !store
            .verify_session_secret(&sid("worker"), &sec("sec-old"))
            .unwrap()
    );
    assert!(
        store
            .verify_session_secret(&sid("worker"), &sec("sec-new"))
            .unwrap()
    );

    // Pending messages queued before expiry remain drainable after reclaim.
    let drained = store
        .drain_unread(&sid("worker"), ts(63_500), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].body, "survives reclaim");
}

fn contract_static_identity_takeover_and_unauth_rejection<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    let hank_secret = sec("hank-static-secret");
    let allow_policy = StaticIdentityPolicy {
        secret: hank_secret.clone(),
        allow_takeover: true,
        dormant_seed: false,
    };
    let locked_policy = StaticIdentityPolicy {
        secret: hank_secret.clone(),
        allow_takeover: false,
        dormant_seed: false,
    };

    // Register a peer to exchange messages with hank.
    store
        .register(register_input(
            "agnes",
            Harness::Antigravity,
            "sec-agnes",
            1_000,
            60,
        ))
        .unwrap();

    // Missing or wrong secret fails even on first registration of a static identity.
    for provided in [None, Some(sec("wrong-secret"))] {
        let err = store.register(RegisterInput {
            provided_secret: provided,
            static_identity: Some(allow_policy.clone()),
            ..register_input("hank", Harness::ClaudeCode, "gen-ignored", 1_000, 60)
        });
        assert!(matches!(
            err,
            Err(StorageError::Domain(
                DomainError::UnauthorizedSession { .. }
            ))
        ));
    }

    // First authorized registration persists the configured secret.
    let first = store
        .register(RegisterInput {
            provided_secret: Some(hank_secret.clone()),
            static_identity: Some(allow_policy.clone()),
            workspace: "/repo/claude".to_owned(),
            supports_claude_channel: true,
            ..register_input("hank", Harness::ClaudeCode, "gen-ignored", 1_000, 60)
        })
        .unwrap();
    assert!(first.created);
    assert!(!first.superseded_existing);
    assert_eq!(first.session_secret, hank_secret);

    // Enqueue a pending message for hank before vendor switch.
    store
        .send_message(SendMessageInput {
            from_session: sid("agnes"),
            to_session: sid("hank"),
            thread_id: Some("handoff".to_owned()),
            idempotency_key: None,
            body: "queued across vendor switch".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_500),
        })
        .unwrap();

    // With allow_takeover=false, live takeover is rejected even with matching secret.
    let locked_err = store.register(RegisterInput {
        provided_secret: Some(hank_secret.clone()),
        has_active_listener: true,
        static_identity: Some(locked_policy),
        ..register_input("hank", Harness::Codex, "gen-ignored", 2_000, 60)
    });
    assert!(matches!(
        locked_err,
        Err(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // With allow_takeover=true, Codex immediately supersedes Claude even while listening,
    // retaining configured secret, original registered_at, and queued messages.
    let taken_over = store
        .register(RegisterInput {
            provided_secret: Some(hank_secret.clone()),
            has_active_listener: true,
            workspace: "/repo/codex".to_owned(),
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            static_identity: Some(allow_policy.clone()),
            ..register_input("hank", Harness::Codex, "gen-ignored", 2_000, 60)
        })
        .unwrap();
    assert!(!taken_over.created);
    assert!(taken_over.superseded_existing);
    assert_eq!(taken_over.session_secret, hank_secret);
    assert_eq!(
        taken_over.session.vendor,
        ClientVendor::Known(Harness::Codex)
    );
    assert_eq!(taken_over.session.workspace, "/repo/codex");
    assert_eq!(taken_over.session.mode, RegisterMode::OnDemand);
    assert_eq!(taken_over.session.registered_at, ts(1_000));
    assert_eq!(taken_over.session.last_seen_at, ts(2_000));
    assert!(
        store
            .verify_session_secret(&sid("hank"), &hank_secret)
            .unwrap()
    );

    // Even after clean exit AND past TTL expiry, unauthenticated hijack is rejected.
    assert!(store.mark_session_exited(&sid("hank"), ts(2_500)).unwrap());
    let unauth_past_ttl = store.register(RegisterInput {
        provided_secret: None,
        static_identity: Some(allow_policy),
        ..register_input("hank", Harness::OpenCode, "gen-hijack", 100_000, 60)
    });
    assert!(matches!(
        unauth_past_ttl,
        Err(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // Queued message remains intact and drainable.
    let drained = store
        .drain_unread(&sid("hank"), ts(2_600), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].body, "queued across vendor switch");
}

fn contract_mark_session_exited_and_reclaim<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    // Unknown session returns false.
    assert!(!store.mark_session_exited(&sid("ghost"), ts(1_000)).unwrap());

    store
        .register(register_input(
            "sender",
            Harness::Codex,
            "sec-sender",
            1_000,
            3_600,
        ))
        .unwrap();
    store
        .register(register_input(
            "worker",
            Harness::Antigravity,
            "sec-old",
            1_000,
            3_600,
        ))
        .unwrap();
    store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("worker"),
            thread_id: Some("exit-test".to_owned()),
            idempotency_key: None,
            body: "queued before exit".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_100),
        })
        .unwrap();

    assert!(
        store
            .mark_session_exited(&sid("worker"), ts(1_200))
            .unwrap()
    );
    assert_eq!(
        store
            .get_session(&sid("worker"))
            .unwrap()
            .unwrap()
            .exited_at,
        Some(ts(1_200))
    );

    // Exited session disappears from active listings even within TTL.
    let active = store.list_sessions(ts(1_300), 3_600).unwrap();
    let active_ids: Vec<&str> = active.iter().map(|p| p.session_id.as_str()).collect();
    assert_eq!(active_ids, vec!["sender"]);

    // Active listener still blocks unauthorized reclaim of an exited session.
    let blocked = store.register(RegisterInput {
        has_active_listener: true,
        ..register_input("worker", Harness::Codex, "sec-hijack", 1_350, 3_600)
    });
    assert!(matches!(
        blocked,
        Err(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // Without an active listener, exited session reclaims immediately, rotating secret and clearing exited_at.
    let reclaimed = store
        .register(register_input(
            "worker",
            Harness::OpenCode,
            "sec-new",
            1_400,
            3_600,
        ))
        .unwrap();
    assert!(reclaimed.created);
    assert_eq!(reclaimed.session_secret, sec("sec-new"));
    assert_eq!(reclaimed.session.exited_at, None);
    assert!(
        !store
            .verify_session_secret(&sid("worker"), &sec("sec-old"))
            .unwrap()
    );
    assert!(
        store
            .verify_session_secret(&sid("worker"), &sec("sec-new"))
            .unwrap()
    );

    let drained = store
        .drain_unread(&sid("worker"), ts(1_500), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].body, "queued before exit");
}

fn contract_list_sessions_ordering_ttl_and_unread_counts<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    // Register out of alphabetical order to verify deterministic ascending session_id sort.
    store
        .register(register_input(
            "charlie",
            Harness::Codex,
            "sec-c",
            5_000,
            60,
        ))
        .unwrap();
    store
        .register(register_input(
            "alpha",
            Harness::Antigravity,
            "sec-a",
            10_000,
            60,
        ))
        .unwrap();
    store
        .register(register_input(
            "bravo",
            Harness::ClaudeCode,
            "sec-b",
            10_000,
            60,
        ))
        .unwrap();

    // Send 2 pending messages to alpha, revoke 1, deliver 0 -> unread_count == 1.
    let revoked_msg = store
        .send_message(SendMessageInput {
            from_session: sid("bravo"),
            to_session: sid("alpha"),
            thread_id: None,
            idempotency_key: None,
            body: "revoke me".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(10_100),
        })
        .unwrap()
        .message;
    store
        .send_message(SendMessageInput {
            from_session: sid("bravo"),
            to_session: sid("alpha"),
            thread_id: None,
            idempotency_key: None,
            body: "keep me".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(10_200),
        })
        .unwrap();
    store
        .revoke_message(&sid("bravo"), revoked_msg.id, ts(10_300))
        .unwrap();

    // At now = 65_000 with ttl = 60 (cutoff = 5_000), charlie (last_seen_at = 5_000) is included.
    let at_boundary = store.list_sessions(ts(65_000), 60).unwrap();
    let ids: Vec<&str> = at_boundary.iter().map(|p| p.session_id.as_str()).collect();
    assert_eq!(ids, vec!["alpha", "bravo", "charlie"]);
    assert_eq!(at_boundary[0].unread_count, 1);
    assert_eq!(at_boundary[1].unread_count, 0);
    assert_eq!(at_boundary[2].unread_count, 0);

    // At now = 65_001 with ttl = 60 (cutoff = 5_001), charlie is excluded.
    let past_boundary = store.list_sessions(ts(65_001), 60).unwrap();
    let ids_after: Vec<&str> = past_boundary
        .iter()
        .map(|p| p.session_id.as_str())
        .collect();
    assert_eq!(ids_after, vec!["alpha", "bravo"]);
}

fn contract_send_and_drain_unread_fifo<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    store
        .register(register_input(
            "sender",
            Harness::ClaudeCode,
            "sec-s",
            1_000,
            3_600,
        ))
        .unwrap();
    store
        .register(register_input(
            "receiver",
            Harness::Antigravity,
            "sec-r",
            1_000,
            3_600,
        ))
        .unwrap();
    store
        .register(register_input(
            "bystander",
            Harness::Codex,
            "sec-b",
            1_000,
            3_600,
        ))
        .unwrap();

    // Reject empty body and unknown recipient.
    let empty_err = store.send_message(SendMessageInput {
        from_session: sid("sender"),
        to_session: sid("receiver"),
        thread_id: None,
        idempotency_key: None,
        body: "   \n\t ".to_owned(),
        metadata: BTreeMap::new(),
        require_ack: false,
        ack_timeout_seconds: None,
        unread_alert_at: None,
        now: ts(1_100),
    });
    assert!(matches!(
        empty_err,
        Err(StorageError::Domain(DomainError::EmptyMessageBody))
    ));

    let unknown_err = store.send_message(SendMessageInput {
        from_session: sid("sender"),
        to_session: sid("nobody"),
        thread_id: None,
        idempotency_key: None,
        body: "hello".to_owned(),
        metadata: BTreeMap::new(),
        require_ack: false,
        ack_timeout_seconds: None,
        unread_alert_at: None,
        now: ts(1_100),
    });
    assert!(matches!(
        unknown_err,
        Err(StorageError::Domain(
            DomainError::UnknownTargetSession { .. }
        ))
    ));

    let m1_stored = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: Some("  thread-1  ".to_owned()),
            idempotency_key: None,
            body: "  first line  ".to_owned(),
            metadata: BTreeMap::from([("k".to_owned(), "v".to_owned())]),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_200),
        })
        .unwrap();
    assert!(!m1_stored.deduplicated);
    let m1 = m1_stored.message;
    let m2_stored = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: Some("   ".to_owned()),
            idempotency_key: None,
            body: "second".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_300),
        })
        .unwrap();
    assert!(!m2_stored.deduplicated);
    let m2 = m2_stored.message;
    let other = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("bystander"),
            thread_id: None,
            idempotency_key: None,
            body: "for bystander".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_350),
        })
        .unwrap()
        .message;

    assert!(m1.id < m2.id && m2.id < other.id);
    assert_eq!(m1.status, DeliveryStatus::Pending);
    assert_eq!(m1.thread_id.as_deref(), Some("thread-1"));
    assert_eq!(m1.body, "  first line  ");
    assert_eq!(m2.thread_id, None);

    // Mark receiver exited before drain to confirm drain clears exited_at and advances last_seen_at.
    assert!(
        store
            .mark_session_exited(&sid("receiver"), ts(1_400))
            .unwrap()
    );

    let drained = store
        .drain_unread(&sid("receiver"), ts(1_500), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].id, m1.id);
    assert_eq!(drained[0].body, "  first line  ");
    assert_eq!(drained[0].metadata.get("k").map(String::as_str), Some("v"));
    assert_eq!(
        drained[0].status,
        DeliveryStatus::Delivered { at: ts(1_500) }
    );
    assert_eq!(drained[1].id, m2.id);
    assert_eq!(
        drained[1].status,
        DeliveryStatus::Delivered { at: ts(1_500) }
    );

    let receiver_record = store.get_session(&sid("receiver")).unwrap().unwrap();
    assert_eq!(receiver_record.last_seen_at, ts(1_500));
    assert_eq!(receiver_record.exited_at, None);

    // Subsequent drain with an earlier timestamp does not regress last_seen_at and returns empty.
    let second_drain = store
        .drain_unread(&sid("receiver"), ts(1_450), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert!(second_drain.is_empty());
    assert_eq!(
        store
            .get_session(&sid("receiver"))
            .unwrap()
            .unwrap()
            .last_seen_at,
        ts(1_500)
    );

    // Bystander's message remains untouched.
    let bystander_msgs = store
        .drain_unread(&sid("bystander"), ts(1_600), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(bystander_msgs.len(), 1);
    assert_eq!(bystander_msgs[0].id, other.id);
}

fn contract_send_message_idempotency_keys<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    for (name, secret) in [
        ("sender-a", "sec-a"),
        ("sender-b", "sec-b"),
        ("peer-1", "sec-1"),
        ("peer-2", "sec-2"),
    ] {
        store
            .register(register_input(
                name,
                Harness::Antigravity,
                secret,
                1_000,
                3_600,
            ))
            .unwrap();
    }

    let key = IdempotencyKey::parse("idem-key-1").unwrap();

    // 1. First insert stores idempotency_key with deduplicated = false.
    let first = store
        .send_message(SendMessageInput {
            from_session: sid("sender-a"),
            to_session: sid("peer-1"),
            thread_id: Some("  t1  ".to_owned()),
            idempotency_key: Some(key.clone()),
            body: "hello idempotent".to_owned(),
            metadata: BTreeMap::from([("attempt".to_owned(), "1".to_owned())]),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_100),
        })
        .unwrap();
    assert!(!first.deduplicated);
    assert_eq!(first.message.idempotency_key.as_ref(), Some(&key));
    assert_eq!(first.message.thread_id.as_deref(), Some("t1"));

    // 2. Matching retry returns original record with deduplicated = true and inserts no second row.
    let retry = store
        .send_message(SendMessageInput {
            from_session: sid("sender-a"),
            to_session: sid("peer-1"),
            thread_id: Some("t1".to_owned()),
            idempotency_key: Some(key.clone()),
            body: "hello idempotent".to_owned(),
            metadata: BTreeMap::from([("attempt".to_owned(), "2".to_owned())]),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_200),
        })
        .unwrap();
    assert!(retry.deduplicated);
    assert_eq!(retry.message, first.message);

    // 3. Reusing the key with different recipient, thread, or body fails with IdempotencyConflict.
    for (to, thread, body) in [
        ("peer-2", Some("t1"), "hello idempotent"),
        ("peer-1", Some("t2"), "hello idempotent"),
        ("peer-1", None, "hello idempotent"),
        ("peer-1", Some("t1"), "mutated body"),
    ] {
        let err = store
            .send_message(SendMessageInput {
                from_session: sid("sender-a"),
                to_session: sid(to),
                thread_id: thread.map(ToOwned::to_owned),
                idempotency_key: Some(key.clone()),
                body: body.to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(1_300),
            })
            .unwrap_err();
        assert!(matches!(
            err,
            StorageError::Domain(DomainError::IdempotencyConflict {
                idempotency_key,
                existing_message_id,
            }) if idempotency_key == key && existing_message_id == first.message.id
        ));
    }

    // 4. Different sender is isolated and can use the same key with a different payload.
    let other_sender = store
        .send_message(SendMessageInput {
            from_session: sid("sender-b"),
            to_session: sid("peer-2"),
            thread_id: None,
            idempotency_key: Some(key.clone()),
            body: "independent sender".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_400),
        })
        .unwrap();
    assert!(!other_sender.deduplicated);
    assert_ne!(other_sender.message.id, first.message.id);
    assert_eq!(other_sender.message.idempotency_key.as_ref(), Some(&key));

    // 5. Keyless sends with identical payloads are allowed repeatedly and create distinct rows.
    let k1 = store
        .send_message(SendMessageInput {
            from_session: sid("sender-a"),
            to_session: sid("peer-2"),
            thread_id: None,
            idempotency_key: None,
            body: "repeatable".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_500),
        })
        .unwrap();
    let k2 = store
        .send_message(SendMessageInput {
            from_session: sid("sender-a"),
            to_session: sid("peer-2"),
            thread_id: None,
            idempotency_key: None,
            body: "repeatable".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_501),
        })
        .unwrap();
    assert!(!k1.deduplicated);
    assert!(!k2.deduplicated);
    assert!(k1.message.id < k2.message.id);

    // 6. After delivery, draining yields only 1 row for peer-1 and preserves idempotency_key;
    // retrying the delivered keyed message still deduplicates without inserting a new row.
    let drained = store
        .drain_unread(&sid("peer-1"), ts(1_600), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].id, first.message.id);
    assert_eq!(drained[0].idempotency_key.as_ref(), Some(&key));

    let retry_after_delivery = store
        .send_message(SendMessageInput {
            from_session: sid("sender-a"),
            to_session: sid("peer-1"),
            thread_id: Some("t1".to_owned()),
            idempotency_key: Some(key.clone()),
            body: "hello idempotent".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_700),
        })
        .unwrap();
    assert!(retry_after_delivery.deduplicated);
    assert_eq!(retry_after_delivery.message.id, first.message.id);
    assert_eq!(
        retry_after_delivery.message.status,
        DeliveryStatus::Delivered { at: ts(1_600) }
    );
    assert!(
        store
            .drain_unread(&sid("peer-1"), ts(1_800), RedeliveryPolicy::DISABLED)
            .unwrap()
            .is_empty()
    );

    // 7. Revoking a keyed message preserves idempotency_key, and retrying still deduplicates.
    let revoke_key = IdempotencyKey::parse("idem-revoke").unwrap();
    let pending_rev = store
        .send_message(SendMessageInput {
            from_session: sid("sender-a"),
            to_session: sid("peer-1"),
            thread_id: None,
            idempotency_key: Some(revoke_key.clone()),
            body: "revoke keyed".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_900),
        })
        .unwrap();
    let revoked = store
        .revoke_message(&sid("sender-a"), pending_rev.message.id, ts(1_950))
        .unwrap();
    assert_eq!(revoked.idempotency_key.as_ref(), Some(&revoke_key));

    let retry_after_revoke = store
        .send_message(SendMessageInput {
            from_session: sid("sender-a"),
            to_session: sid("peer-1"),
            thread_id: None,
            idempotency_key: Some(revoke_key),
            body: "revoke keyed".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(2_000),
        })
        .unwrap();
    assert!(retry_after_revoke.deduplicated);
    assert_eq!(retry_after_revoke.message, revoked);
}

fn contract_drain_matching_reply<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    for (name, secret) in [
        ("sender", "sec-s"),
        ("target", "sec-t"),
        ("bystander", "sec-b"),
    ] {
        store
            .register(register_input(
                name,
                Harness::Antigravity,
                secret,
                1_000,
                3_600,
            ))
            .unwrap();
    }

    // 1. Before `since` (1_500) -> must not match.
    store
        .send_message(SendMessageInput {
            from_session: sid("target"),
            to_session: sid("sender"),
            thread_id: Some("t1".to_owned()),
            idempotency_key: None,
            body: "too old".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_200),
        })
        .unwrap();
    // 2. Wrong sender at >= since -> must not match.
    store
        .send_message(SendMessageInput {
            from_session: sid("bystander"),
            to_session: sid("sender"),
            thread_id: Some("t1".to_owned()),
            idempotency_key: None,
            body: "wrong peer".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_600),
        })
        .unwrap();
    // 3. Wrong thread at >= since -> must not match Some("t1"), but matches None.
    store
        .send_message(SendMessageInput {
            from_session: sid("target"),
            to_session: sid("sender"),
            thread_id: Some("t2".to_owned()),
            idempotency_key: None,
            body: "other thread".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_700),
        })
        .unwrap();
    // 4 & 5. Two matching replies on t1 at >= since -> earliest claimed first.
    let first_match = store
        .send_message(SendMessageInput {
            from_session: sid("target"),
            to_session: sid("sender"),
            thread_id: Some("t1".to_owned()),
            idempotency_key: None,
            body: "first match".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_800),
        })
        .unwrap()
        .message;
    let second_match = store
        .send_message(SendMessageInput {
            from_session: sid("target"),
            to_session: sid("sender"),
            thread_id: Some("t1".to_owned()),
            idempotency_key: None,
            body: "second match".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_900),
        })
        .unwrap()
        .message;

    // Mark sender exited to confirm drain_matching_reply refreshes heartbeat and clears exited_at.
    assert!(
        store
            .mark_session_exited(&sid("sender"), ts(1_950))
            .unwrap()
    );

    let claimed = store
        .drain_matching_reply(
            &sid("sender"),
            &sid("target"),
            Some("t1"),
            ts(1_500),
            ts(2_000),
            RedeliveryPolicy::DISABLED,
        )
        .unwrap()
        .expect("earliest matching reply must be claimed");
    assert_eq!(claimed.id, first_match.id);
    assert_eq!(claimed.status, DeliveryStatus::Delivered { at: ts(2_000) });

    let sender_rec = store.get_session(&sid("sender")).unwrap().unwrap();
    assert_eq!(sender_rec.last_seen_at, ts(2_000));
    assert_eq!(sender_rec.exited_at, None);

    // Unthreaded (None) matches earliest remaining from target >= since ("other thread").
    let unthreaded = store
        .drain_matching_reply(
            &sid("sender"),
            &sid("target"),
            None,
            ts(1_500),
            ts(2_100),
            RedeliveryPolicy::DISABLED,
        )
        .unwrap()
        .expect("unthreaded claim must pick earliest remaining message from target >= since");
    assert_eq!(unthreaded.body, "other thread");

    // Second t1 reply is claimed next.
    let claimed_second = store
        .drain_matching_reply(
            &sid("sender"),
            &sid("target"),
            Some("t1"),
            ts(1_500),
            ts(2_200),
            RedeliveryPolicy::DISABLED,
        )
        .unwrap()
        .expect("second matching reply must be claimed");
    assert_eq!(claimed_second.id, second_match.id);

    // No further matching reply on t1.
    assert!(
        store
            .drain_matching_reply(
                &sid("sender"),
                &sid("target"),
                Some("t1"),
                ts(1_500),
                ts(2_300),
                RedeliveryPolicy::DISABLED,
            )
            .unwrap()
            .is_none()
    );

    // Unmatched messages remain intact for drain_unread.
    let remaining = store
        .drain_unread(&sid("sender"), ts(2_400), RedeliveryPolicy::DISABLED)
        .unwrap();
    let bodies: Vec<&str> = remaining.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, vec!["too old", "wrong peer"]);
}

fn contract_revoke_message<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    store
        .register(register_input(
            "sender",
            Harness::Antigravity,
            "sec-s",
            1_000,
            3_600,
        ))
        .unwrap();
    store
        .register(register_input(
            "receiver",
            Harness::Codex,
            "sec-r",
            1_000,
            3_600,
        ))
        .unwrap();

    // Unknown message ID.
    let missing_err = store
        .revoke_message(&sid("sender"), MessageId::new(999).unwrap(), ts(1_050))
        .unwrap_err();
    assert!(matches!(
        missing_err,
        StorageError::Domain(DomainError::UnknownMessage { .. })
    ));

    let pending = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: Some("revoke".to_owned()),
            idempotency_key: None,
            body: "withdraw".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_100),
        })
        .unwrap()
        .message;
    let delivered_target = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: Some("keep".to_owned()),
            idempotency_key: None,
            body: "keep".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_200),
        })
        .unwrap()
        .message;

    // Unauthorized revocation by recipient fails.
    let unauth_err = store
        .revoke_message(&sid("receiver"), pending.id, ts(1_250))
        .unwrap_err();
    assert!(matches!(
        unauth_err,
        StorageError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    // Authorized revocation succeeds.
    let revoked = store
        .revoke_message(&sid("sender"), pending.id, ts(1_300))
        .unwrap();
    assert_eq!(revoked.id, pending.id);
    assert_eq!(revoked.status, DeliveryStatus::Revoked { at: ts(1_300) });

    // Revoking an already-revoked message fails with MessageNotRevocable(Revoked).
    let already_revoked_err = store
        .revoke_message(&sid("sender"), pending.id, ts(1_350))
        .unwrap_err();
    assert!(matches!(
        already_revoked_err,
        StorageError::Domain(DomainError::MessageNotRevocable {
            state: DeliveryState::Revoked,
            ..
        })
    ));

    // Revoked message is neither counted as unread nor returned by drain_matching_reply / drain_unread.
    assert!(
        store
            .drain_matching_reply(
                &sid("receiver"),
                &sid("sender"),
                Some("revoke"),
                ts(1_000),
                ts(1_400),
                RedeliveryPolicy::DISABLED,
            )
            .unwrap()
            .is_none()
    );
    let delivered = store
        .drain_unread(&sid("receiver"), ts(1_500), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].id, delivered_target.id);

    // Revoking an already-delivered message fails with MessageNotRevocable(Delivered).
    let delivered_err = store
        .revoke_message(&sid("sender"), delivered_target.id, ts(1_600))
        .unwrap_err();
    assert!(matches!(
        delivered_err,
        StorageError::Domain(DomainError::MessageNotRevocable {
            state: DeliveryState::Delivered,
            ..
        })
    ));
}

fn contract_prune_expired<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    store
        .register(register_input(
            "stale",
            Harness::Codex,
            "sec-stale",
            1_000,
            30,
        ))
        .unwrap();
    store
        .register(register_input(
            "boundary",
            Harness::Antigravity,
            "sec-boundary",
            30_000,
            30,
        ))
        .unwrap();
    store
        .register(register_input(
            "active",
            Harness::OpenCode,
            "sec-active",
            50_000,
            30,
        ))
        .unwrap();

    // Message TO stale (should be pruned with stale) and message FROM stale TO active (must survive).
    store
        .send_message(SendMessageInput {
            from_session: sid("active"),
            to_session: sid("stale"),
            thread_id: None,
            idempotency_key: None,
            body: "to stale".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(50_100),
        })
        .unwrap();
    store
        .send_message(SendMessageInput {
            from_session: sid("stale"),
            to_session: sid("active"),
            thread_id: None,
            idempotency_key: None,
            body: "from stale to active".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_500),
        })
        .unwrap();

    // At now = 60_000 with ttl = 30s, cutoff = 30_000:
    // stale (1_500) < 30_000 -> pruned; boundary (30_000) >= 30_000 -> kept; active (50_100) -> kept.
    let removed = store.prune_expired(ts(60_000), 30).unwrap();
    assert_eq!(removed, 1);

    assert!(store.get_session(&sid("stale")).unwrap().is_none());
    assert!(
        !store
            .verify_session_secret(&sid("stale"), &sec("sec-stale"))
            .unwrap()
    );
    assert!(store.get_session(&sid("boundary")).unwrap().is_some());
    assert!(store.get_session(&sid("active")).unwrap().is_some());

    // Message to active survives; message to pruned stale was dropped.
    let active_msgs = store
        .drain_unread(&sid("active"), ts(60_100), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(active_msgs.len(), 1);
    assert_eq!(active_msgs[0].body, "from stale to active");

    let stale_msgs = store
        .drain_unread(&sid("stale"), ts(60_200), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert!(stale_msgs.is_empty());
}

fn contract_prune_expired_preserves_protected_static_and_non_pruned_targets<S: BrokerStore>(
    make_store: fn() -> S,
) {
    let mut store = make_store();
    let static_secret = sec("sec-static-bot");

    store
        .register(register_input(
            "stale",
            Harness::Codex,
            "sec-stale",
            1_000,
            30,
        ))
        .unwrap();
    store
        .register(RegisterInput {
            provided_secret: Some(static_secret.clone()),
            generated_secret: static_secret.clone(),
            static_identity: Some(StaticIdentityPolicy {
                secret: static_secret,
                allow_takeover: true,
                dormant_seed: false,
            }),
            ..register_input("static-bot", Harness::ClaudeCode, "ignored", 1_000, 30)
        })
        .unwrap();
    store
        .register(RegisterInput {
            vendor: ClientVendor::parse("static").unwrap(),
            workspace: "/".to_owned(),
            ..register_input("dormant-bot", Harness::Codex, "sec-dormant", 1_000, 30)
        })
        .unwrap();
    store
        .register(register_input(
            "active",
            Harness::OpenCode,
            "sec-active",
            50_000,
            30,
        ))
        .unwrap();

    // Enqueue pending, delivered, and revoked messages addressed to `stale`.
    let to_stale_delivered = store
        .send_message(SendMessageInput {
            from_session: sid("active"),
            to_session: sid("stale"),
            thread_id: None,
            idempotency_key: None,
            body: "delivered to stale".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_100),
        })
        .unwrap()
        .message;
    store
        .drain_unread(&sid("stale"), ts(1_200), RedeliveryPolicy::DISABLED)
        .unwrap();
    let to_stale_pending = store
        .send_message(SendMessageInput {
            from_session: sid("active"),
            to_session: sid("stale"),
            thread_id: None,
            idempotency_key: None,
            body: "pending to stale".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(50_100),
        })
        .unwrap()
        .message;
    let to_stale_revoked = store
        .send_message(SendMessageInput {
            from_session: sid("active"),
            to_session: sid("stale"),
            thread_id: None,
            idempotency_key: None,
            body: "revoked to stale".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(50_200),
        })
        .unwrap()
        .message;
    store
        .revoke_message(&sid("active"), to_stale_revoked.id, ts(50_250))
        .unwrap();

    // Messages addressed to protected static, dormant static, and active targets must survive.
    let from_stale_to_active = store
        .send_message(SendMessageInput {
            from_session: sid("stale"),
            to_session: sid("active"),
            thread_id: None,
            idempotency_key: None,
            body: "from stale to active".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_500),
        })
        .unwrap()
        .message;
    let to_static = store
        .send_message(SendMessageInput {
            from_session: sid("active"),
            to_session: sid("static-bot"),
            thread_id: None,
            idempotency_key: None,
            body: "keep for static-bot".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(50_300),
        })
        .unwrap()
        .message;
    let to_dormant = store
        .send_message(SendMessageInput {
            from_session: sid("active"),
            to_session: sid("dormant-bot"),
            thread_id: None,
            idempotency_key: None,
            body: "keep for dormant-bot".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(50_400),
        })
        .unwrap()
        .message;

    // First prune removes only `stale` and all messages addressed to `stale`.
    assert_eq!(store.prune_expired(ts(60_000), 30).unwrap(), 1);
    assert!(store.get_session(&sid("stale")).unwrap().is_none());
    assert!(store.get_session(&sid("static-bot")).unwrap().is_some());
    assert!(store.get_session(&sid("dormant-bot")).unwrap().is_some());
    assert!(store.get_session(&sid("active")).unwrap().is_some());

    for pruned_id in [
        to_stale_delivered.id,
        to_stale_pending.id,
        to_stale_revoked.id,
    ] {
        assert!(matches!(
            store.get_message(&sid("active"), pruned_id),
            Err(StorageError::Domain(DomainError::UnknownMessage { .. }))
        ));
    }

    let active_history_ids: Vec<MessageId> = store
        .list_messages(&MessageHistoryQuery::new(sid("active")))
        .unwrap()
        .into_iter()
        .map(|msg| msg.id)
        .collect();
    assert_eq!(
        active_history_ids,
        vec![from_stale_to_active.id, to_static.id, to_dormant.id]
    );

    // Second prune expires `active` too, while both static identities and their messages survive.
    assert_eq!(store.prune_expired(ts(120_000), 30).unwrap(), 1);
    assert!(store.get_session(&sid("active")).unwrap().is_none());
    assert!(store.get_session(&sid("static-bot")).unwrap().is_some());
    assert!(store.get_session(&sid("dormant-bot")).unwrap().is_some());
    assert_eq!(
        store
            .get_message(&sid("static-bot"), to_static.id)
            .unwrap()
            .body,
        "keep for static-bot"
    );
    assert_eq!(
        store
            .get_message(&sid("dormant-bot"), to_dormant.id)
            .unwrap()
            .body,
        "keep for dormant-bot"
    );
}

fn contract_mcp_sessions_round_trip<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    let mcp_id = "mcp-contract-session";

    assert!(store.load_mcp_session(mcp_id).unwrap().is_none());

    store
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: mcp_id.to_owned(),
            initialize_params_json: r#"{"protocolVersion":"2025-03-26"}"#.to_owned(),
            bound_session_id: None,
            session_epoch: 1,
            updated_at_ms: ts(1_000),
        })
        .unwrap();
    let saved = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(saved.bound_session_id, None);
    assert_eq!(saved.session_epoch, 1);
    assert_eq!(saved.updated_at_ms, ts(1_000));

    store
        .bind_mcp_session(mcp_id, &sid("peer-1"), 2, ts(2_000))
        .unwrap();
    let bound = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(bound.bound_session_id, Some(sid("peer-1")));
    assert_eq!(bound.session_epoch, 2);
    assert_eq!(bound.updated_at_ms, ts(2_000));

    // Re-saving with bound_session_id = None preserves existing binding and epoch.
    store
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: mcp_id.to_owned(),
            initialize_params_json: r#"{"protocolVersion":"2025-06-18"}"#.to_owned(),
            bound_session_id: None,
            session_epoch: 1,
            updated_at_ms: ts(3_000),
        })
        .unwrap();
    let reloaded = store.load_mcp_session(mcp_id).unwrap().unwrap();
    assert_eq!(reloaded.bound_session_id, Some(sid("peer-1")));
    assert_eq!(reloaded.session_epoch, 2);
    assert_eq!(
        reloaded.initialize_params_json,
        r#"{"protocolVersion":"2025-06-18"}"#
    );
    assert_eq!(reloaded.updated_at_ms, ts(3_000));

    store.delete_mcp_session(mcp_id).unwrap();
    assert!(store.load_mcp_session(mcp_id).unwrap().is_none());
}

fn contract_list_messages_history_scoping_filters_and_non_destructive<S: BrokerStore>(
    make_store: fn() -> S,
) {
    let mut store = make_store();
    for (name, secret) in [
        ("hank", "sec-hank"),
        ("agnes", "sec-agnes"),
        ("eve", "sec-eve"),
    ] {
        store
            .register(register_input(
                name,
                Harness::ClaudeCode,
                secret,
                1_000,
                3_600,
            ))
            .unwrap();
    }

    let send = |store: &mut S, from: &str, to: &str, thread: Option<&str>, body: &str, at: i64| {
        store
            .send_message(SendMessageInput {
                from_session: sid(from),
                to_session: sid(to),
                thread_id: thread.map(ToOwned::to_owned),
                idempotency_key: None,
                body: body.to_owned(),
                metadata: BTreeMap::from([("tag".to_owned(), body.to_owned())]),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(at),
            })
            .unwrap()
            .message
    };

    let m1 = send(
        &mut store,
        "hank",
        "agnes",
        Some("Deploy"),
        "m1 h->a",
        1_100,
    );
    let m2 = send(
        &mut store,
        "agnes",
        "hank",
        Some("Deploy"),
        "m2 a->h",
        1_200,
    );
    let m3 = send(&mut store, "agnes", "eve", Some("Deploy"), "m3 a->e", 1_300);
    let m4 = send(&mut store, "hank", "eve", Some("Side"), "m4 h->e", 1_400);
    let m5 = send(&mut store, "hank", "hank", None, "m5 self", 1_500);
    let m6 = send(
        &mut store,
        "agnes",
        "hank",
        Some("Deploy"),
        "m6 a->h",
        1_600,
    );
    let m7 = send(&mut store, "hank", "agnes", Some("Other"), "m7 h->a", 1_700);

    // Deliver m2 and m6 to hank, revoke m4 from hank, leave m1 & m7 pending for agnes.
    let drained_hank = store
        .drain_unread(&sid("hank"), ts(1_800), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained_hank.len(), 3); // m2, m5, m6
    store
        .revoke_message(&sid("hank"), m4.id, ts(1_850))
        .unwrap();

    // 1. Unfiltered caller history includes all states in id ASC, excludes third-party m3.
    let all_hank = store
        .list_messages(&MessageHistoryQuery::new(sid("hank")))
        .unwrap();
    assert_eq!(
        all_hank.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m1.id, m2.id, m4.id, m5.id, m6.id, m7.id]
    );
    assert_eq!(all_hank[0].status, DeliveryStatus::Pending);
    assert_eq!(
        all_hank[1].status,
        DeliveryStatus::Delivered { at: ts(1_800) }
    );
    assert_eq!(
        all_hank[2].status,
        DeliveryStatus::Revoked { at: ts(1_850) }
    );

    // 2. Peer filter returns bidirectional messages between hank and agnes only.
    let hank_agnes = store
        .list_messages(&MessageHistoryQuery {
            peer: Some(sid("agnes")),
            ..MessageHistoryQuery::new(sid("hank"))
        })
        .unwrap();
    assert_eq!(
        hank_agnes.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m1.id, m2.id, m6.id, m7.id]
    );

    // 3. Peer == caller returns self-messages deduplicated once.
    let self_only = store
        .list_messages(&MessageHistoryQuery {
            peer: Some(sid("hank")),
            ..MessageHistoryQuery::new(sid("hank"))
        })
        .unwrap();
    assert_eq!(
        self_only.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m5.id]
    );

    // 4. Combined peer + thread filter (with whitespace normalization) and blank thread collapsing to unfiltered.
    let peer_thread = store
        .list_messages(&MessageHistoryQuery {
            peer: Some(sid("agnes")),
            thread_id: Some("  Deploy  ".to_owned()),
            ..MessageHistoryQuery::new(sid("hank"))
        })
        .unwrap();
    assert_eq!(
        peer_thread.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m1.id, m2.id, m6.id]
    );
    let blank_thread = store
        .list_messages(&MessageHistoryQuery {
            thread_id: Some("   ".to_owned()),
            ..MessageHistoryQuery::new(sid("hank"))
        })
        .unwrap();
    assert_eq!(
        blank_thread.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m1.id, m2.id, m4.id, m5.id, m6.id, m7.id]
    );

    // 5. since_id=None with limit=2 returns latest 2 matching messages ordered id ASC.
    let latest_two = store
        .list_messages(&MessageHistoryQuery {
            peer: Some(sid("agnes")),
            limit: 2,
            ..MessageHistoryQuery::new(sid("hank"))
        })
        .unwrap();
    assert_eq!(
        latest_two.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m6.id, m7.id]
    );

    // 6. since_id=Some(cursor) paginates forward deterministically by id ASC.
    let page1 = store
        .list_messages(&MessageHistoryQuery {
            since_id: Some(m1.id),
            limit: 2,
            ..MessageHistoryQuery::new(sid("hank"))
        })
        .unwrap();
    assert_eq!(
        page1.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m2.id, m4.id]
    );
    let page2 = store
        .list_messages(&MessageHistoryQuery {
            since_id: Some(m4.id),
            limit: 2,
            ..MessageHistoryQuery::new(sid("hank"))
        })
        .unwrap();
    assert_eq!(
        page2.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m5.id, m6.id]
    );

    // 7. Third-party caller eve cannot see hank <-> agnes messages.
    let eve_agnes = store
        .list_messages(&MessageHistoryQuery {
            peer: Some(sid("agnes")),
            ..MessageHistoryQuery::new(sid("eve"))
        })
        .unwrap();
    assert_eq!(
        eve_agnes.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m3.id]
    );
    let eve_all = store
        .list_messages(&MessageHistoryQuery::new(sid("eve")))
        .unwrap();
    assert_eq!(
        eve_all.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m3.id, m4.id]
    );

    // 8. Limit == 0 returns empty; limit > MAX_HISTORY_LIMIT clamps to MAX_HISTORY_LIMIT.
    assert!(
        store
            .list_messages(&MessageHistoryQuery {
                limit: 0,
                ..MessageHistoryQuery::new(sid("hank"))
            })
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        MessageHistoryQuery {
            limit: MAX_HISTORY_LIMIT + 50,
            ..MessageHistoryQuery::new(sid("hank"))
        }
        .effective_limit(),
        MAX_HISTORY_LIMIT
    );

    // 9. Reads are non-destructive: agnes's pending messages (m1, m7) remain pending and drainable.
    let agnes_unread = store
        .list_sessions(ts(1_900), 3_600)
        .unwrap()
        .into_iter()
        .find(|p| p.session_id == sid("agnes"))
        .unwrap()
        .unread_count;
    assert_eq!(agnes_unread, 2);
    let agnes_drained = store
        .drain_unread(&sid("agnes"), ts(1_950), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(
        agnes_drained.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![m1.id, m7.id]
    );
}

fn contract_ack_message_and_get_message_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    for (name, secret) in [("hank", "sec-h"), ("agnes", "sec-a"), ("eve", "sec-e")] {
        store
            .register(register_input(name, Harness::Codex, secret, 1_000, 3_600))
            .unwrap();
    }

    let m_walk = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "ship release".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_100),
        })
        .unwrap()
        .message;
    let m_fail = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "verify smoke".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_110),
        })
        .unwrap()
        .message;
    let m_revoked = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: None,
            idempotency_key: None,
            body: "cancel".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_120),
        })
        .unwrap()
        .message;
    let m_pending_ack = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: None,
            idempotency_key: None,
            body: "ack before drain".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_130),
        })
        .unwrap()
        .message;

    // Newly inserted messages default to unacked.
    assert_eq!(m_walk.ack_state, AckState::Unacked);
    assert_eq!(m_walk.ack_updated_at_ms, None);
    assert_eq!(m_walk.ack_note, None);

    // Revoke m_revoked before draining.
    store
        .revoke_message(&sid("hank"), m_revoked.id, ts(1_150))
        .unwrap();

    // Acking m_pending_ack while still pending (e.g. after MCP Channel push) atomically promotes
    // it to Delivered, increments delivery_attempts, prevents revocation, and excludes it from drain_unread.
    let pre_acked = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m_pending_ack.id,
            status: AckStatus::Accepted,
            note: Some("seen early".to_owned()),
            now: ts(1_160),
        })
        .unwrap();
    assert_eq!(
        pre_acked.status,
        DeliveryStatus::Delivered { at: ts(1_160) }
    );
    assert_eq!(pre_acked.delivery_attempts, 1);
    assert_eq!(pre_acked.ack_state, AckState::Accepted);
    assert_eq!(pre_acked.ack_updated_at_ms, Some(ts(1_160)));
    assert_eq!(pre_acked.ack_note.as_deref(), Some("seen early"));
    assert!(matches!(
        store.revoke_message(&sid("hank"), m_pending_ack.id, ts(1_170)),
        Err(StorageError::Domain(DomainError::MessageNotRevocable {
            state: DeliveryState::Delivered,
            ..
        }))
    ));

    let drained = store
        .drain_unread(&sid("agnes"), ts(1_200), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 2);
    assert!(drained.iter().all(|m| m.id != m_pending_ack.id));

    // Unknown message ID -> UnknownMessage.
    let missing = MessageId::new(9_999).unwrap();
    assert!(matches!(
        store.get_message(&sid("hank"), missing),
        Err(StorageError::Domain(DomainError::UnknownMessage { .. }))
    ));
    assert!(matches!(
        store.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: missing,
            status: AckStatus::Accepted,
            note: None,
            now: ts(1_210),
        }),
        Err(StorageError::Domain(DomainError::UnknownMessage { .. }))
    ));

    // get_message scoping: sender and recipient allowed; third-party eve denied.
    assert_eq!(
        store.get_message(&sid("hank"), m_walk.id).unwrap().id,
        m_walk.id
    );
    assert_eq!(
        store.get_message(&sid("agnes"), m_walk.id).unwrap().id,
        m_walk.id
    );
    assert!(matches!(
        store.get_message(&sid("eve"), m_walk.id),
        Err(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // Sender and third party cannot ack -> UnauthorizedAck.
    for caller in ["hank", "eve"] {
        assert!(matches!(
            store.ack_message(AckMessageInput {
                caller_session: sid(caller),
                message_id: m_walk.id,
                status: AckStatus::Accepted,
                note: None,
                now: ts(1_220),
            }),
            Err(StorageError::Domain(DomainError::UnauthorizedAck { .. }))
        ));
    }

    // Revoked message cannot be acked -> InvalidAckTransition.
    assert!(matches!(
        store.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m_revoked.id,
            status: AckStatus::Accepted,
            note: None,
            now: ts(1_225),
        }),
        Err(StorageError::Domain(DomainError::InvalidAckTransition {
            delivery_state: DeliveryState::Revoked,
            ..
        }))
    ));

    // Oversized note rejected cleanly.
    assert!(matches!(
        store.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m_walk.id,
            status: AckStatus::Accepted,
            note: Some("z".repeat(MAX_ACK_NOTE_BYTES + 1)),
            now: ts(1_226),
        }),
        Err(StorageError::Domain(DomainError::InvalidAckNote { .. }))
    ));

    // Walk accepted -> started -> finished, inspecting via get_message and list_messages.
    let accepted = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m_walk.id,
            status: AckStatus::Accepted,
            note: Some("starting soon".to_owned()),
            now: ts(1_230),
        })
        .unwrap();
    assert_eq!(accepted.ack_state, AckState::Accepted);
    assert_eq!(accepted.ack_updated_at_ms, Some(ts(1_230)));
    assert_eq!(accepted.ack_note.as_deref(), Some("starting soon"));

    let started = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m_walk.id,
            status: AckStatus::Started,
            note: None,
            now: ts(1_240),
        })
        .unwrap();
    assert_eq!(started.ack_state, AckState::Started);
    assert_eq!(started.ack_updated_at_ms, Some(ts(1_240)));
    assert_eq!(started.ack_note, None);

    let finished = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m_walk.id,
            status: AckStatus::Finished,
            note: Some("release complete".to_owned()),
            now: ts(1_250),
        })
        .unwrap();
    assert_eq!(finished.ack_state, AckState::Finished);
    assert_eq!(finished.ack_updated_at_ms, Some(ts(1_250)));
    assert_eq!(finished.ack_note.as_deref(), Some("release complete"));

    // Terminal finished rejects further transition.
    assert!(matches!(
        store.ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m_walk.id,
            status: AckStatus::Failed,
            note: None,
            now: ts(1_260),
        }),
        Err(StorageError::Domain(DomainError::InvalidAckTransition {
            current: AckState::Finished,
            requested: AckStatus::Failed,
            ..
        }))
    ));

    // Separate failed transition with note is terminal too.
    let failed = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m_fail.id,
            status: AckStatus::Failed,
            note: Some("smoke check timed out".to_owned()),
            now: ts(1_270),
        })
        .unwrap();
    assert_eq!(failed.ack_state, AckState::Failed);
    assert_eq!(failed.ack_note.as_deref(), Some("smoke check timed out"));

    assert_eq!(
        store.get_message(&sid("hank"), m_walk.id).unwrap(),
        finished
    );
    assert_eq!(store.get_message(&sid("hank"), m_fail.id).unwrap(), failed);

    // list_messages reflects persisted ack fields identically across backends.
    let history = store
        .list_messages(&MessageHistoryQuery::new(sid("hank")))
        .unwrap();
    let hist_walk = history.iter().find(|m| m.id == m_walk.id).unwrap();
    assert_eq!(*hist_walk, finished);
}

fn contract_ack_lease_expiry_and_bounded_redelivery_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    for (id, secret) in [("hank", "sec-h"), ("agnes", "sec-a")] {
        store
            .register(register_input(id, Harness::Codex, secret, 1_000, 3_600))
            .unwrap();
    }

    // 1. Storage rejects invalid ack lease inputs symmetrically.
    assert!(matches!(
        store.send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: None,
            idempotency_key: None,
            body: "bad zero timeout".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(0),
            unread_alert_at: None,
            now: ts(1_050),
        }),
        Err(StorageError::Domain(DomainError::InvalidAckTimeout { .. }))
    ));
    assert!(matches!(
        store.send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: None,
            idempotency_key: None,
            body: "missing timeout".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(1_050),
        }),
        Err(StorageError::Domain(DomainError::InvalidAckTimeout { .. }))
    ));
    assert!(matches!(
        store.send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: None,
            idempotency_key: None,
            body: "timeout without require_ack".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: Some(30),
            unread_alert_at: None,
            now: ts(1_050),
        }),
        Err(StorageError::Domain(DomainError::InvalidAckTimeout { .. }))
    ));

    // 2. Idempotency key participates in (require_ack, ack_timeout_seconds) fingerprinting.
    let idem_key = IdempotencyKey::parse("lease-idem-1").unwrap();
    let leased = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: Some(idem_key.clone()),
            body: "run deploy".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(2_000),
        })
        .unwrap();
    assert!(!leased.deduplicated);
    assert!(leased.message.require_ack);
    assert_eq!(leased.message.ack_timeout_seconds, Some(10));
    assert_eq!(leased.message.ack_deadline_at_ms, None);
    assert_eq!(leased.message.delivery_attempts, 0);

    let dedup = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: Some(idem_key.clone()),
            body: "run deploy".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(2_100),
        })
        .unwrap();
    assert!(dedup.deduplicated);
    assert_eq!(dedup.message, leased.message);

    assert!(matches!(
        store.send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: Some(idem_key),
            body: "run deploy".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(20),
            unread_alert_at: None,
            now: ts(2_200),
        }),
        Err(StorageError::Domain(
            DomainError::IdempotencyConflict { .. }
        ))
    ));

    // 3. Draining a require_ack message sets ack_deadline_at_ms = delivered_at + timeout*1000
    //    and increments delivery_attempts = 1.
    let first_drain = store
        .drain_unread(&sid("agnes"), ts(5_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(first_drain.len(), 1);
    assert_eq!(first_drain[0].id, leased.message.id);
    assert_eq!(first_drain[0].delivery_attempts, 1);
    assert_eq!(first_drain[0].ack_deadline_at_ms, Some(ts(15_000)));
    assert!(!first_drain[0].is_ack_expired(ts(14_999)));
    assert!(first_drain[0].is_ack_expired(ts(15_000)));

    // 4. With redelivery disabled, draining past expiry returns empty and keeps attempt = 1.
    let disabled_drain = store
        .drain_unread(&sid("agnes"), ts(16_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert!(disabled_drain.is_empty());
    let stored_after_disabled = store.get_message(&sid("hank"), leased.message.id).unwrap();
    assert_eq!(stored_after_disabled.delivery_attempts, 1);
    assert!(stored_after_disabled.is_ack_expired(ts(16_000)));

    // 5. With redelivery enabled (max_delivery_attempts = 3), draining before expiry does not redeliver.
    let before_expiry = store
        .drain_unread(&sid("agnes"), ts(14_999), RedeliveryPolicy::enabled(3))
        .unwrap();
    assert!(before_expiry.is_empty());

    // 6. Draining at/after expiry re-queues and redelivers (attempt 2, fresh deadline).
    let attempt2 = store
        .drain_unread(&sid("agnes"), ts(15_000), RedeliveryPolicy::enabled(3))
        .unwrap();
    assert_eq!(attempt2.len(), 1);
    assert_eq!(attempt2[0].id, leased.message.id);
    assert_eq!(attempt2[0].delivery_attempts, 2);
    assert_eq!(attempt2[0].ack_deadline_at_ms, Some(ts(25_000)));
    assert!(!attempt2[0].is_ack_expired(ts(24_999)));

    // 7. Attempt 3 reaches max_delivery_attempts; a 4th drain past expiry stops redelivery.
    let attempt3 = store
        .drain_unread(&sid("agnes"), ts(26_000), RedeliveryPolicy::enabled(3))
        .unwrap();
    assert_eq!(attempt3.len(), 1);
    assert_eq!(attempt3[0].delivery_attempts, 3);
    assert_eq!(attempt3[0].ack_deadline_at_ms, Some(ts(36_000)));

    let exhausted = store
        .drain_unread(&sid("agnes"), ts(40_000), RedeliveryPolicy::enabled(3))
        .unwrap();
    assert!(exhausted.is_empty());
    let final_record = store.get_message(&sid("hank"), leased.message.id).unwrap();
    assert_eq!(final_record.delivery_attempts, 3);
    assert!(final_record.is_ack_expired(ts(40_000)));

    // 8. Acknowledging a require_ack message prevents expiry and prevents redelivery.
    let acked_msg = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("ReplyLease".to_owned()),
            idempotency_key: None,
            body: "ack before expiry".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(5),
            unread_alert_at: None,
            now: ts(50_000),
        })
        .unwrap()
        .message;
    let claimed = store
        .drain_matching_reply(
            &sid("agnes"),
            &sid("hank"),
            Some("ReplyLease"),
            ts(50_000),
            ts(51_000),
            RedeliveryPolicy::enabled(3),
        )
        .unwrap()
        .expect("reply must be claimed");
    assert_eq!(claimed.id, acked_msg.id);
    assert_eq!(claimed.delivery_attempts, 1);
    assert_eq!(claimed.ack_deadline_at_ms, Some(ts(56_000)));

    // Accepting at t = 52_000 renews the 5s lease deadline to 57_000.
    let accepted = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: acked_msg.id,
            status: AckStatus::Accepted,
            note: Some("working".to_owned()),
            now: ts(52_000),
        })
        .unwrap();
    assert_eq!(accepted.ack_deadline_at_ms, Some(ts(57_000)));
    let before_renewed_expiry = store
        .drain_unread(&sid("agnes"), ts(56_999), RedeliveryPolicy::enabled(3))
        .unwrap();
    assert!(before_renewed_expiry.is_empty());
    let loaded_acked = store.get_message(&sid("hank"), acked_msg.id).unwrap();
    assert!(!loaded_acked.is_ack_expired(ts(56_999)));
    assert!(loaded_acked.is_ack_expired(ts(57_000)));

    // Crashing after `accepted` past the renewed deadline (57_000) requeues cleanly with ack_state reset to Unacked.
    let redelivered_after_accepted = store
        .drain_unread(&sid("agnes"), ts(58_000), RedeliveryPolicy::enabled(3))
        .unwrap();
    assert_eq!(redelivered_after_accepted.len(), 1);
    assert_eq!(redelivered_after_accepted[0].id, acked_msg.id);
    assert_eq!(redelivered_after_accepted[0].ack_state, AckState::Unacked);
    assert_eq!(redelivered_after_accepted[0].ack_updated_at_ms, None);
    assert_eq!(redelivered_after_accepted[0].ack_note, None);
    assert_eq!(redelivered_after_accepted[0].delivery_attempts, 2);
    assert_eq!(
        redelivered_after_accepted[0].ack_deadline_at_ms,
        Some(ts(63_000))
    );

    // Transitioning to `started` renews the deadline (and repeated `started` heartbeats renew again).
    let started_1 = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: acked_msg.id,
            status: AckStatus::Started,
            note: Some("step 1".to_owned()),
            now: ts(59_000),
        })
        .unwrap();
    assert_eq!(started_1.ack_deadline_at_ms, Some(ts(64_000)));
    let started_2 = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: acked_msg.id,
            status: AckStatus::Started,
            note: Some("step 2".to_owned()),
            now: ts(61_000),
        })
        .unwrap();
    assert_eq!(started_2.ack_deadline_at_ms, Some(ts(66_000)));
    assert!(
        store
            .claim_due_ack_expiry_alerts(ts(65_999), 10)
            .unwrap()
            .is_empty()
    );

    // Once the `started` lease lapses at 66_000, it is NEVER auto-requeued even when redelivery is enabled,
    // `is_ack_expired` is true, and `claim_due_ack_expiry_alerts` claims it atomically once.
    assert!(
        store
            .drain_unread(&sid("agnes"), ts(66_000), RedeliveryPolicy::enabled(3))
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .drain_matching_reply(
                &sid("agnes"),
                &sid("hank"),
                Some("ReplyLease"),
                ts(50_000),
                ts(66_000),
                RedeliveryPolicy::enabled(3),
            )
            .unwrap()
            .is_none()
    );
    let expired_started = store.get_message(&sid("hank"), acked_msg.id).unwrap();
    assert!(expired_started.is_ack_expired(ts(66_000)));
    assert_eq!(expired_started.ack_state, AckState::Started);
    assert_eq!(expired_started.delivery_attempts, 2);

    let claimed_alerts = store.claim_due_ack_expiry_alerts(ts(66_000), 10).unwrap();
    assert_eq!(claimed_alerts.len(), 1);
    assert_eq!(claimed_alerts[0].id, acked_msg.id);
    assert_eq!(claimed_alerts[0].ack_expiry_alert_sent_at, Some(ts(66_000)));
    assert!(
        store
            .claim_due_ack_expiry_alerts(ts(66_500), 10)
            .unwrap()
            .is_empty()
    );

    // Transitioning to terminal `finished` clears ack_deadline_at_ms so ack_expired stays false,
    // while preserving the historical `ack_expiry_alert_sent_at` audit timestamp.
    let finished = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: acked_msg.id,
            status: AckStatus::Finished,
            note: Some("done".to_owned()),
            now: ts(67_000),
        })
        .unwrap();
    assert_eq!(finished.ack_deadline_at_ms, None);
    assert!(!finished.is_ack_expired(ts(999_000)));
    assert_eq!(finished.ack_expiry_alert_sent_at, Some(ts(66_000)));

    // 8b. Acknowledging a still-pending require_ack message (e.g. Claude MCP Channel push) promotes
    //     it to Delivered, arms its lease deadline, prevents unread alerts/revoke, and fires ack-expiry alert.
    let pushed_msg = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("ChannelPush".to_owned()),
            idempotency_key: None,
            body: "pushed via channel".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(5),
            unread_alert_at: Some(ts(68_500)),
            now: ts(68_000),
        })
        .unwrap()
        .message;
    let pushed_started = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: pushed_msg.id,
            status: AckStatus::Started,
            note: Some("picked up from push".to_owned()),
            now: ts(68_100),
        })
        .unwrap();
    assert_eq!(
        pushed_started.status,
        DeliveryStatus::Delivered { at: ts(68_100) }
    );
    assert_eq!(pushed_started.delivery_attempts, 1);
    assert_eq!(pushed_started.ack_deadline_at_ms, Some(ts(73_100)));
    assert!(
        store
            .claim_due_unread_alerts(ts(69_000), 10)
            .unwrap()
            .is_empty()
    );
    let pushed_claimed = store.claim_due_ack_expiry_alerts(ts(73_100), 10).unwrap();
    assert_eq!(pushed_claimed.len(), 1);
    assert_eq!(pushed_claimed[0].id, pushed_msg.id);

    // 8c. drain_matching_reply requeues an expired `accepted` message cleanly, resetting ack fields.
    let reply_accepted = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("ReplyAcceptedReset".to_owned()),
            idempotency_key: None,
            body: "accepted then crashed".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(5),
            unread_alert_at: None,
            now: ts(69_000),
        })
        .unwrap()
        .message;
    let _ = store
        .drain_matching_reply(
            &sid("agnes"),
            &sid("hank"),
            Some("ReplyAcceptedReset"),
            ts(69_000),
            ts(69_100),
            RedeliveryPolicy::enabled(3),
        )
        .unwrap()
        .expect("first reply delivery");
    store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: reply_accepted.id,
            status: AckStatus::Accepted,
            note: Some("pre-crash note".to_owned()),
            now: ts(69_200),
        })
        .unwrap();
    let redelivered_reply = store
        .drain_matching_reply(
            &sid("agnes"),
            &sid("hank"),
            Some("ReplyAcceptedReset"),
            ts(69_000),
            ts(74_200),
            RedeliveryPolicy::enabled(3),
        )
        .unwrap()
        .expect("expired accepted reply must requeue cleanly");
    assert_eq!(redelivered_reply.id, reply_accepted.id);
    assert_eq!(redelivered_reply.delivery_attempts, 2);
    assert_eq!(redelivered_reply.ack_state, AckState::Unacked);
    assert_eq!(redelivered_reply.ack_updated_at_ms, None);
    assert_eq!(redelivered_reply.ack_note, None);
    assert_eq!(redelivered_reply.ack_deadline_at_ms, Some(ts(79_200)));

    // 9. drain_matching_reply redelivers only the matching expired message, leaving unrelated expired messages untouched.
    let other_msg = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("OtherThread".to_owned()),
            idempotency_key: None,
            body: "other expired".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(5),
            unread_alert_at: None,
            now: ts(70_000),
        })
        .unwrap()
        .message;
    let target_msg = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("TargetThread".to_owned()),
            idempotency_key: None,
            body: "target expired".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(5),
            unread_alert_at: None,
            now: ts(70_100),
        })
        .unwrap()
        .message;
    let both_drained = store
        .drain_unread(&sid("agnes"), ts(71_000), RedeliveryPolicy::enabled(3))
        .unwrap();
    assert_eq!(both_drained.len(), 2);

    // At t = 77_000 both are expired; drain_matching_reply on TargetThread redelivers ONLY target_msg.
    let re_claimed = store
        .drain_matching_reply(
            &sid("agnes"),
            &sid("hank"),
            Some("TargetThread"),
            ts(70_000),
            ts(77_000),
            RedeliveryPolicy::enabled(3),
        )
        .unwrap()
        .expect("expired TargetThread message must be redelivered");
    assert_eq!(re_claimed.id, target_msg.id);
    assert_eq!(re_claimed.delivery_attempts, 2);
    assert_eq!(re_claimed.ack_deadline_at_ms, Some(ts(82_000)));

    // OtherThread remains untouched at attempt 1, delivered at 71_000.
    let untouched = store.get_message(&sid("hank"), other_msg.id).unwrap();
    assert_eq!(untouched.delivery_attempts, 1);
    assert_eq!(
        untouched.status,
        DeliveryStatus::Delivered { at: ts(71_000) }
    );
    assert_eq!(untouched.ack_deadline_at_ms, Some(ts(76_000)));
}

fn contract_vendor_canonicalization_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    // Empty / whitespace-only vendor strings are rejected identically across stores.
    for bad_vendor in [String::new(), "   ".to_owned()] {
        let err = store.register(RegisterInput {
            vendor: ClientVendor::Other(bad_vendor),
            ..register_input("bad-vendor", Harness::Codex, "sec-bad", 1_000, 60)
        });
        assert!(matches!(
            err,
            Err(StorageError::Domain(DomainError::InvalidVendor { .. }))
        ));
    }

    // Known vendor aliases passed via ClientVendor::Other are canonicalized to Known.
    let reg = store
        .register(RegisterInput {
            vendor: ClientVendor::Other("codex".to_owned()),
            ..register_input("alias-codex", Harness::Antigravity, "sec-alias", 1_000, 60)
        })
        .unwrap();
    assert_eq!(reg.session.vendor, ClientVendor::Known(Harness::Codex));
    let fetched = store.get_session(&sid("alias-codex")).unwrap().unwrap();
    assert_eq!(fetched.vendor, ClientVendor::Known(Harness::Codex));

    let reg_mixed = store
        .register(RegisterInput {
            vendor: ClientVendor::Other(" CLAUDE-CODE ".to_owned()),
            ..register_input("alias-claude", Harness::Antigravity, "sec-c", 1_000, 60)
        })
        .unwrap();
    assert_eq!(
        reg_mixed.session.vendor,
        ClientVendor::Known(Harness::ClaudeCode)
    );

    // Custom vendor strings are normalized identically via ClientVendor::parse.
    let expected_custom = ClientVendor::parse(" Custom-Bot ").unwrap();
    let reg_custom = store
        .register(RegisterInput {
            vendor: ClientVendor::Other(" Custom-Bot ".to_owned()),
            ..register_input("custom-bot", Harness::Antigravity, "sec-bot", 1_000, 60)
        })
        .unwrap();
    assert_eq!(reg_custom.session.vendor, expected_custom);
    assert_eq!(
        store
            .get_session(&sid("custom-bot"))
            .unwrap()
            .unwrap()
            .vendor,
        expected_custom
    );
}

fn contract_query_and_caller_awareness_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    store
        .register(register_input("hank", Harness::Codex, "sec-h", 1_000, 60))
        .unwrap();
    store
        .register(RegisterInput {
            mode: RegisterMode::OnDemand,
            workspace: "/repo/ops".to_owned(),
            ..register_input("agnes", Harness::ClaudeCode, "sec-a", 1_000, 60)
        })
        .unwrap();
    store
        .register(register_input(
            "ops",
            Harness::Antigravity,
            "sec-o",
            1_000,
            60,
        ))
        .unwrap();

    // Thread "Deploy": hank -> agnes (delivered, acked finished) and agnes -> hank (pending).
    let m1 = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "CONTRACT_SECRET_1".to_owned(),
            metadata: BTreeMap::from([("env".to_owned(), "prod".to_owned())]),
            require_ack: true,
            ack_timeout_seconds: Some(20),
            unread_alert_at: None,
            now: ts(10_000),
        })
        .unwrap()
        .message;
    store
        .drain_unread(&sid("agnes"), ts(11_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: m1.id,
            status: AckStatus::Started,
            note: Some("running".to_owned()),
            now: ts(12_000),
        })
        .unwrap();

    // Self-addressed message for hank to verify `peer == caller` scoping.
    let m2_self = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("hank"),
            thread_id: None,
            idempotency_key: None,
            body: "CONTRACT_SECRET_SELF".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(20_000),
        })
        .unwrap()
        .message;

    // Pending message hank -> ops at 39_500 (500ms old at now = 40_000).
    let m3_recent = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("ops"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "CONTRACT_SECRET_3".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: Some(ts(50_000)),
            now: ts(39_500),
        })
        .unwrap()
        .message;

    // Mark agnes exited; keep ops in active_listeners past TTL.
    store
        .mark_session_exited(&sid("agnes"), ts(30_000))
        .unwrap();

    let now = ts(40_000);
    let active_listeners = BTreeSet::from([sid("ops")]);
    let hank_id = sid("hank");
    let ctx = StorageQueryContext::new(now, 60)
        .with_caller(Some(&hank_id))
        .with_active_listeners(&active_listeners);

    // 1. Sessions view: excludes exited agnes by default; includes agnes when Stale is requested.
    let QueryResponse::Sessions(active_sessions) = store
        .query(&Query::sessions(SessionSelector::default()), &ctx)
        .unwrap()
    else {
        panic!("expected sessions response");
    };
    let active_ids: Vec<&str> = active_sessions
        .iter()
        .map(|s| s.session_id.as_str())
        .collect();
    assert_eq!(active_ids, vec!["hank", "ops"]);
    assert_eq!(active_sessions[1].status, RecipientStatus::Listening);
    assert_eq!(active_sessions[1].unread_count, 1);

    let QueryResponse::Sessions(stale_sessions) = store
        .query(
            &Query::sessions(SessionSelector {
                status: vec![RecipientStatus::Stale],
                ..SessionSelector::default()
            }),
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected sessions response");
    };
    assert_eq!(stale_sessions.len(), 1);
    assert_eq!(stale_sessions[0].session_id, sid("agnes"));

    // 2. Messages view: include_body without caller fails closed; redacted metadata omits body/ack_note.
    let unbound_ctx = StorageQueryContext::new(now, 60);
    assert!(matches!(
        store.query(&Query::messages(MessageFilter::default()), &unbound_ctx),
        Err(StorageError::Domain(DomainError::SessionNotBound))
    ));

    let QueryResponse::Messages(subsecond) = store
        .query(
            &Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    max_age_seconds: Some(0),
                    ..MessageFilter::default()
                }),
                include_body: false,
                ..Query::default()
            },
            &unbound_ctx,
        )
        .unwrap()
    else {
        panic!("expected messages response");
    };
    assert_eq!(subsecond.len(), 1);
    assert_eq!(subsecond[0].id, m3_recent.id);
    assert_eq!(subsecond[0].body, None);

    // peer == caller with include_body=true matches only self-addressed messages.
    let QueryResponse::Messages(self_only) = store
        .query(
            &Query::messages(MessageFilter {
                peer: Some("hank".to_owned()),
                ..MessageFilter::default()
            }),
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected messages response");
    };
    assert_eq!(self_only.len(), 1);
    assert_eq!(self_only[0].id, m2_self.id);
    assert_eq!(self_only[0].body.as_deref(), Some("CONTRACT_SECRET_SELF"));

    // ack_expired filter at now=40_000 matches m1 (started at 12_000 with 20s timeout -> deadline 32_000).
    let QueryResponse::Messages(expired) = store
        .query(
            &Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    ack_expired: Some(true),
                    ..MessageFilter::default()
                }),
                include_body: false,
                ..Query::default()
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected messages response");
    };
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].id, m1.id);
    assert!(expired[0].ack_expired);
    assert_eq!(expired[0].ack_note, None);

    // 3. Threads view: "Deploy" aggregates 3 participants (agnes, hank, ops) and latest m3_recent.
    let QueryResponse::Threads(threads) = store
        .query(
            &Query {
                view: QueryView::Threads,
                sort: Some(QuerySort::LastSeenDesc),
                ..Query::default()
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected threads response");
    };
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[0].thread_id.as_deref(), Some("Deploy"));
    assert_eq!(
        threads[0].participants,
        vec![sid("agnes"), sid("hank"), sid("ops")]
    );
    assert_eq!(threads[0].latest_message_id, m3_recent.id);
    assert_eq!(threads[0].ack_expired_count, 1);

    // 4. Summary view: CountsByState and CountsByVendor.
    let QueryResponse::Summary(by_state) = store
        .query(
            &Query {
                view: QueryView::Summary,
                group_by: Some(SummaryGroupBy::CountsByState),
                sort: Some(QuerySort::IdAsc),
                ..Query::default()
            },
            &ctx,
        )
        .unwrap()
    else {
        panic!("expected summary response");
    };
    assert_eq!(by_state.len(), 2);
    assert_eq!(by_state[0].key, "delivered");
    assert_eq!(by_state[0].count, 1);
    assert_eq!(by_state[1].key, "pending");
    assert_eq!(by_state[1].count, 2);

    // 5. caller_awareness: OldestFirst vs NewestFirst, min_age_seconds, and max_items = 0.
    let oldest = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &hank_id,
            now,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 1,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert_eq!(oldest.pending_outbound_total, 2);
    assert_eq!(oldest.pending_inbound_count, 1);
    assert_eq!(oldest.pending_outbound.len(), 1);
    assert_eq!(oldest.pending_outbound[0].message_id, m2_self.id);

    let newest = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &hank_id,
            now,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 1,
            order: CallerAwarenessOrder::NewestFirst,
        })
        .unwrap();
    assert_eq!(newest.pending_outbound[0].message_id, m3_recent.id);
    assert_eq!(newest.pending_outbound[0].unread_alert_at, Some(ts(50_000)));

    let zero_cap = store
        .caller_awareness(&CallerAwarenessRequest {
            session_id: &hank_id,
            now,
            session_ttl_seconds: 60,
            min_age_seconds: 0,
            max_items: 0,
            order: CallerAwarenessOrder::OldestFirst,
        })
        .unwrap();
    assert_eq!(zero_cap.pending_outbound_total, 0);
    assert!(zero_cap.pending_outbound.is_empty());
    assert_eq!(zero_cap.pending_inbound_count, 1);
}

fn contract_session_conversation_id_and_metadata_parity<S: BrokerStore>(make_store: fn() -> S) {
    use crate::core::{
        MAX_CONVERSATION_ID_BYTES, MAX_SESSION_METADATA_ENTRIES, MAX_SESSION_METADATA_KEY_BYTES,
        MAX_SESSION_METADATA_VALUE_BYTES,
    };

    let mut store = make_store();

    // 1. Reject invalid conversation_id and metadata before persistence.
    let bad_conv_len = store.register(RegisterInput {
        conversation_id: Some("c".repeat(MAX_CONVERSATION_ID_BYTES + 1)),
        ..register_input("bad-conv", Harness::Antigravity, "sec-1", 1_000, 60)
    });
    assert!(matches!(
        bad_conv_len,
        Err(StorageError::Domain(
            DomainError::InvalidConversationId { .. }
        ))
    ));

    let bad_conv_ctrl = store.register(RegisterInput {
        conversation_id: Some("conv\nid".to_owned()),
        ..register_input("bad-conv-ctrl", Harness::Antigravity, "sec-1", 1_000, 60)
    });
    assert!(matches!(
        bad_conv_ctrl,
        Err(StorageError::Domain(
            DomainError::InvalidConversationId { .. }
        ))
    ));

    let bad_meta_count: BTreeMap<String, String> = (0..=MAX_SESSION_METADATA_ENTRIES)
        .map(|i| (format!("k{i:02}"), "v".to_owned()))
        .collect();
    assert!(matches!(
        store.register(RegisterInput {
            metadata: bad_meta_count,
            ..register_input("bad-meta-count", Harness::Codex, "sec-1", 1_000, 60)
        }),
        Err(StorageError::Domain(
            DomainError::InvalidSessionMetadata { .. }
        ))
    ));

    for bad_meta in [
        BTreeMap::from([("   ".to_owned(), "v".to_owned())]),
        BTreeMap::from([(" padded".to_owned(), "v".to_owned())]),
        BTreeMap::from([("bad\x00key".to_owned(), "v".to_owned())]),
        BTreeMap::from([(
            "k".repeat(MAX_SESSION_METADATA_KEY_BYTES + 1),
            "v".to_owned(),
        )]),
        BTreeMap::from([(
            "k".to_owned(),
            "v".repeat(MAX_SESSION_METADATA_VALUE_BYTES + 1),
        )]),
    ] {
        assert!(matches!(
            store.register(RegisterInput {
                metadata: bad_meta,
                ..register_input("bad-meta", Harness::Codex, "sec-1", 1_000, 60)
            }),
            Err(StorageError::Domain(
                DomainError::InvalidSessionMetadata { .. }
            ))
        ));
    }

    // 2. Fresh registration trims conversation_id, persists metadata, and returns both in get/list.
    let initial_meta = BTreeMap::from([
        ("transcript_path".to_owned(), "/tmp/t1.jsonl".to_owned()),
        ("tmux_pane".to_owned(), "%10".to_owned()),
    ]);
    let created = store
        .register(RegisterInput {
            conversation_id: Some("  conv-initial-1  ".to_owned()),
            metadata: initial_meta.clone(),
            ..register_input("meta-peer", Harness::Antigravity, "sec-meta", 1_000, 60)
        })
        .unwrap();
    assert!(created.created);
    assert_eq!(
        created.session.conversation_id.as_deref(),
        Some("conv-initial-1")
    );
    assert_eq!(created.session.metadata, initial_meta);

    let fetched = store.get_session(&sid("meta-peer")).unwrap().unwrap();
    assert_eq!(fetched, created.session);

    let listed = store.list_sessions(ts(1_500), 60).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].conversation_id.as_deref(), Some("conv-initial-1"));
    assert_eq!(listed[0].metadata, initial_meta);

    // 3. Authorized refresh omitting conversation_id (None / blank) and metadata ({}) preserves both.
    let preserved = store
        .register(RegisterInput {
            conversation_id: Some("   ".to_owned()),
            metadata: BTreeMap::new(),
            provided_secret: Some(sec("sec-meta")),
            ..register_input("meta-peer", Harness::Antigravity, "sec-ignored", 2_000, 60)
        })
        .unwrap();
    assert!(!preserved.created);
    assert_eq!(
        preserved.session.conversation_id.as_deref(),
        Some("conv-initial-1")
    );
    assert_eq!(preserved.session.metadata, initial_meta);

    // 4. Authorized refresh supplying conversation_id and partial metadata updates + merges keys.
    let merged_update = store
        .register(RegisterInput {
            conversation_id: Some("conv-updated-2".to_owned()),
            metadata: BTreeMap::from([
                ("tmux_pane".to_owned(), "%20".to_owned()),
                ("model".to_owned(), "gemini".to_owned()),
            ]),
            provided_secret: Some(sec("sec-meta")),
            ..register_input("meta-peer", Harness::Antigravity, "sec-ignored", 3_000, 60)
        })
        .unwrap();
    let expected_merged = BTreeMap::from([
        ("model".to_owned(), "gemini".to_owned()),
        ("tmux_pane".to_owned(), "%20".to_owned()),
        ("transcript_path".to_owned(), "/tmp/t1.jsonl".to_owned()),
    ]);
    assert_eq!(
        merged_update.session.conversation_id.as_deref(),
        Some("conv-updated-2")
    );
    assert_eq!(merged_update.session.metadata, expected_merged);

    // 5. Refresh merge that would push total metadata entries over 16 fails without mutating state.
    let overflow_keys: BTreeMap<String, String> = (0..14)
        .map(|i| (format!("extra-{i:02}"), "x".to_owned()))
        .collect();
    assert!(matches!(
        store.register(RegisterInput {
            metadata: overflow_keys,
            provided_secret: Some(sec("sec-meta")),
            ..register_input("meta-peer", Harness::Antigravity, "sec-ignored", 3_500, 60)
        }),
        Err(StorageError::Domain(
            DomainError::InvalidSessionMetadata { .. }
        ))
    ));
    let after_failed_merge = store.get_session(&sid("meta-peer")).unwrap().unwrap();
    assert_eq!(after_failed_merge.metadata, expected_merged);

    // 6. Expiry reclaim resets BOTH conversation_id and metadata to the new registration's values.
    let reclaimed = store
        .register(RegisterInput {
            conversation_id: None,
            metadata: BTreeMap::new(),
            provided_secret: None,
            ..register_input("meta-peer", Harness::Codex, "sec-reclaimed", 100_000, 60)
        })
        .unwrap();
    assert!(reclaimed.created);
    assert_eq!(reclaimed.session.conversation_id, None);
    assert!(reclaimed.session.metadata.is_empty());

    let listed_reclaimed = store.list_sessions(ts(100_500), 60).unwrap();
    assert_eq!(listed_reclaimed.len(), 1);
    assert_eq!(listed_reclaimed[0].conversation_id, None);
    assert!(listed_reclaimed[0].metadata.is_empty());

    // Wire JSON omits empty conversation_id and metadata cleanly.
    let wire_json = serde_json::to_value(&listed_reclaimed[0]).unwrap();
    assert!(wire_json.get("conversation_id").is_none());
    assert!(wire_json.get("metadata").is_none());

    // 7. Exited-session reclaim also resets conversation_id and metadata cleanly.
    let repopulated = store
        .register(RegisterInput {
            conversation_id: Some("conv-before-exit".to_owned()),
            metadata: BTreeMap::from([("old_key".to_owned(), "old_val".to_owned())]),
            provided_secret: Some(sec("sec-reclaimed")),
            ..register_input("meta-peer", Harness::Codex, "sec-ignored", 101_000, 60)
        })
        .unwrap();
    assert_eq!(
        repopulated.session.conversation_id.as_deref(),
        Some("conv-before-exit")
    );
    assert!(
        store
            .mark_session_exited(&sid("meta-peer"), ts(102_000))
            .unwrap()
    );

    let after_exit_reclaim = store
        .register(RegisterInput {
            conversation_id: Some("conv-after-exit".to_owned()),
            metadata: BTreeMap::from([("new_key".to_owned(), "new_val".to_owned())]),
            provided_secret: None,
            ..register_input("meta-peer", Harness::Codex, "sec-fresh", 103_000, 60)
        })
        .unwrap();
    assert!(after_exit_reclaim.created);
    assert_eq!(
        after_exit_reclaim.session.conversation_id.as_deref(),
        Some("conv-after-exit")
    );
    assert_eq!(
        after_exit_reclaim.session.metadata,
        BTreeMap::from([("new_key".to_owned(), "new_val".to_owned())])
    );
}

fn contract_claim_due_unread_alerts_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    for (name, secret) in [
        ("sender", "sec-sender"),
        ("receiver", "sec-receiver"),
        ("other", "sec-other"),
    ] {
        store
            .register(register_input(name, Harness::Codex, secret, 1_000, 3_600))
            .unwrap();
    }

    let send_with_alert =
        |store: &mut S, to: &str, body: &str, now_ms: i64, alert_ms: Option<i64>| {
            store
                .send_message(SendMessageInput {
                    from_session: sid("sender"),
                    to_session: sid(to),
                    thread_id: Some("alerts".to_owned()),
                    idempotency_key: None,
                    body: body.to_owned(),
                    metadata: BTreeMap::new(),
                    require_ack: false,
                    ack_timeout_seconds: None,
                    unread_alert_at: alert_ms.map(ts),
                    now: ts(now_ms),
                })
                .unwrap()
                .message
        };

    // 1. No alert deadline -> never claimed.
    let no_alert = send_with_alert(&mut store, "receiver", "no alert", 1_100, None);
    assert_eq!(no_alert.unread_alert_at, None);
    assert_eq!(no_alert.unread_alert_sent_at, None);

    // 2. Delivered before due -> never claimed.
    let delivered_early =
        send_with_alert(&mut store, "other", "delivered early", 1_200, Some(5_000));
    let drained_other = store
        .drain_unread(&sid("other"), ts(2_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained_other.len(), 1);
    assert_eq!(drained_other[0].id, delivered_early.id);
    assert_eq!(drained_other[0].unread_alert_at, Some(ts(5_000)));
    assert_eq!(drained_other[0].unread_alert_sent_at, None);

    // 3. Revoked before due -> never claimed.
    let revoked_early =
        send_with_alert(&mut store, "receiver", "revoked early", 1_300, Some(5_000));
    let revoked_rec = store
        .revoke_message(&sid("sender"), revoked_early.id, ts(2_100))
        .unwrap();
    assert_eq!(revoked_rec.unread_alert_at, Some(ts(5_000)));
    assert_eq!(revoked_rec.unread_alert_sent_at, None);

    // 4. Four pending messages with out-of-order deadlines and tie-breaking by id ASC:
    //    - m_later_id_earlier_due: alert_at = 6_000 (later id than m_tie_1? Let's insert later!)
    let m_tie_1 = send_with_alert(&mut store, "receiver", "tie-1", 1_400, Some(10_000));
    let m_tie_2 = send_with_alert(&mut store, "receiver", "tie-2", 1_500, Some(10_000));
    let m_earliest = send_with_alert(&mut store, "receiver", "earliest", 1_600, Some(6_000));
    let m_future = send_with_alert(&mut store, "receiver", "future", 1_700, Some(20_000));

    // Before earliest deadline: nothing claimed.
    assert!(
        store
            .claim_due_unread_alerts(ts(5_999), 10)
            .unwrap()
            .is_empty()
    );

    // Limit 0 claims nothing even when rows are due.
    assert!(
        store
            .claim_due_unread_alerts(ts(10_000), 0)
            .unwrap()
            .is_empty()
    );

    // At now = 10_000 with limit = 2: claims m_earliest (6_000), then m_tie_1 (10_000, lower id).
    let batch1 = store.claim_due_unread_alerts(ts(10_000), 2).unwrap();
    let batch1_ids: Vec<MessageId> = batch1.iter().map(|m| m.id).collect();
    assert_eq!(batch1_ids, vec![m_earliest.id, m_tie_1.id]);
    for msg in &batch1 {
        assert_eq!(msg.status, DeliveryStatus::Pending);
        assert_eq!(msg.unread_alert_sent_at, Some(ts(10_000)));
    }

    // Subsequent claim at now = 10_500 claims only the remaining due row (m_tie_2) and never repeats batch1.
    let batch2 = store.claim_due_unread_alerts(ts(10_500), 10).unwrap();
    assert_eq!(batch2.len(), 1);
    assert_eq!(batch2[0].id, m_tie_2.id);
    assert_eq!(batch2[0].unread_alert_at, Some(ts(10_000)));
    assert_eq!(batch2[0].unread_alert_sent_at, Some(ts(10_500)));

    // Immediate re-claim is strictly idempotent (empty).
    assert!(
        store
            .claim_due_unread_alerts(ts(10_500), 10)
            .unwrap()
            .is_empty()
    );

    // Claimed messages remain readable via get_message/list_messages with unread_alert_sent_at intact,
    // and remain pending for drain_unread.
    let fetched = store.get_message(&sid("sender"), m_earliest.id).unwrap();
    assert_eq!(fetched.status, DeliveryStatus::Pending);
    assert_eq!(fetched.unread_alert_at, Some(ts(6_000)));
    assert_eq!(fetched.unread_alert_sent_at, Some(ts(10_000)));

    let history = store
        .list_messages(&MessageHistoryQuery::new(sid("sender")))
        .unwrap();
    let hist_tie_2 = history.iter().find(|m| m.id == m_tie_2.id).unwrap();
    assert_eq!(hist_tie_2.unread_alert_sent_at, Some(ts(10_500)));

    // Advance to exact boundary of m_future (20_000) -> claims m_future and preserves earlier sent_at.
    let batch3 = store.claim_due_unread_alerts(ts(20_000), 10).unwrap();
    assert_eq!(batch3.len(), 1);
    assert_eq!(batch3[0].id, m_future.id);
    assert_eq!(batch3[0].unread_alert_sent_at, Some(ts(20_000)));

    // Receiver drains all pending messages and sees persisted alert timestamps on delivered records.
    let drained = store
        .drain_unread(&sid("receiver"), ts(25_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    let drained_ids: Vec<MessageId> = drained.iter().map(|m| m.id).collect();
    assert_eq!(
        drained_ids,
        vec![
            no_alert.id,
            m_tie_1.id,
            m_tie_2.id,
            m_earliest.id,
            m_future.id
        ]
    );
    let drained_earliest = drained.iter().find(|m| m.id == m_earliest.id).unwrap();
    assert_eq!(drained_earliest.unread_alert_at, Some(ts(6_000)));
    assert_eq!(drained_earliest.unread_alert_sent_at, Some(ts(10_000)));
}

fn contract_send_messages_batch_atomicity_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    for (name, secret) in [
        ("sender", "sec-sender"),
        ("worker-1", "sec-w1"),
        ("worker-2", "sec-w2"),
    ] {
        store
            .register(register_input(name, Harness::Codex, secret, 1_000, 3_600))
            .unwrap();
    }

    // Empty batch is a no-op.
    assert!(store.send_messages_batch(Vec::new()).unwrap().is_empty());

    // Mid-batch failure (unknown target on item #2) rolls back item #1 completely.
    let err = store
        .send_messages_batch(vec![
            SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("worker-1"),
                thread_id: Some("atomic-fail".to_owned()),
                idempotency_key: None,
                body: "must roll back".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(2_000),
            },
            SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("unknown-worker"),
                thread_id: Some("atomic-fail".to_owned()),
                idempotency_key: None,
                body: "causes failure".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(2_000),
            },
        ])
        .unwrap_err();
    assert!(matches!(
        err,
        StorageError::Domain(DomainError::UnknownTargetSession { .. })
    ));
    assert!(
        store
            .drain_unread(&sid("worker-1"), ts(2_100), RedeliveryPolicy::DISABLED)
            .unwrap()
            .is_empty(),
        "mid-batch failure must roll back earlier recipients"
    );

    // Valid multi-recipient batch commits all messages atomically.
    let stored = store
        .send_messages_batch(vec![
            SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("worker-1"),
                thread_id: Some("atomic-ok".to_owned()),
                idempotency_key: None,
                body: "hello batch".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(3_000),
            },
            SendMessageInput {
                from_session: sid("sender"),
                to_session: sid("worker-2"),
                thread_id: Some("atomic-ok".to_owned()),
                idempotency_key: None,
                body: "hello batch".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
                unread_alert_at: None,
                now: ts(3_000),
            },
        ])
        .unwrap();
    assert_eq!(stored.len(), 2);
    assert!(stored[0].message.id < stored[1].message.id);
    assert_eq!(
        store
            .drain_unread(&sid("worker-1"), ts(3_100), RedeliveryPolicy::DISABLED)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .drain_unread(&sid("worker-2"), ts(3_100), RedeliveryPolicy::DISABLED)
            .unwrap()
            .len(),
        1
    );
}

fn contract_claim_and_enqueue_due_alerts_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    store
        .register(register_input(
            "alice",
            Harness::Codex,
            "sec-alice",
            1_000,
            3_600,
        ))
        .unwrap();
    store
        .register(register_input(
            "bob",
            Harness::Codex,
            "sec-bob",
            1_000,
            3_600,
        ))
        .unwrap();
    store
        .register(RegisterInput {
            mode: RegisterMode::SendOnly,
            ..register_input("send-only", Harness::Codex, "sec-so", 1_000, 3_600)
        })
        .unwrap();

    // Unread timeout: one eligible (alice -> bob) and one suppressed (send-only -> bob).
    let unread_ok = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("unread-t".to_owned()),
            idempotency_key: None,
            body: "unread body".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: Some(ts(5_000)),
            now: ts(1_500),
        })
        .unwrap()
        .message;
    let unread_suppressed = store
        .send_message(SendMessageInput {
            from_session: sid("send-only"),
            to_session: sid("bob"),
            thread_id: None,
            idempotency_key: None,
            body: "send-only body".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: Some(ts(5_000)),
            now: ts(1_600),
        })
        .unwrap()
        .message;

    let listeners = BTreeSet::new();
    let zero_ctx = AlertSweepContext {
        now: ts(5_000),
        limit: 0,
        session_ttl_seconds: 3_600,
        active_listeners: &listeners,
    };
    assert_eq!(
        store
            .claim_and_enqueue_due_alerts(AlertSweepKind::UnreadTimeout, &zero_ctx)
            .unwrap()
            .claimed_count,
        0
    );

    let unread_ctx = AlertSweepContext {
        now: ts(5_000),
        limit: 10,
        session_ttl_seconds: 3_600,
        active_listeners: &listeners,
    };
    let unread_outcome = store
        .claim_and_enqueue_due_alerts(AlertSweepKind::UnreadTimeout, &unread_ctx)
        .unwrap();
    assert_eq!(unread_outcome.claimed_count, 2);
    assert_eq!(unread_outcome.enqueued.len(), 1);
    assert_eq!(
        unread_outcome.enqueued[0].from_session,
        sid(BROKER_SYSTEM_SESSION_ID)
    );
    assert_eq!(unread_outcome.enqueued[0].to_session, sid("alice"));
    assert!(is_unread_timeout_alert(&unread_outcome.enqueued[0]));
    assert_eq!(unread_outcome.suppressed.len(), 1);
    assert_eq!(
        unread_outcome.suppressed[0].original_message_id,
        unread_suppressed.id
    );
    assert_eq!(
        unread_outcome.suppressed[0].reason,
        AlertSuppressionReason::SenderSendOnly
    );
    assert_eq!(
        store
            .get_message(&sid("alice"), unread_ok.id)
            .unwrap()
            .unread_alert_sent_at,
        Some(ts(5_000))
    );
    assert_eq!(
        store
            .get_message(&sid("send-only"), unread_suppressed.id)
            .unwrap()
            .unread_alert_sent_at,
        Some(ts(5_000))
    );
    // Repeat sweep is idempotent.
    assert_eq!(
        store
            .claim_and_enqueue_due_alerts(AlertSweepKind::UnreadTimeout, &unread_ctx)
            .unwrap()
            .claimed_count,
        0
    );

    // Ack expiry: deliver and mark Started, then sweep after ack_deadline_at_ms.
    let ack_msg = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("ack-t".to_owned()),
            idempotency_key: None,
            body: "ack body".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(6_000),
        })
        .unwrap()
        .message;
    store
        .drain_unread(&sid("bob"), ts(6_500), RedeliveryPolicy::DISABLED)
        .unwrap();
    store
        .ack_message(AckMessageInput {
            caller_session: sid("bob"),
            message_id: ack_msg.id,
            status: AckStatus::Started,
            note: None,
            now: ts(7_000),
        })
        .unwrap();

    let ack_ctx = AlertSweepContext {
        now: ts(17_000),
        limit: 10,
        session_ttl_seconds: 3_600,
        active_listeners: &listeners,
    };
    let ack_outcome = store
        .claim_and_enqueue_due_alerts(AlertSweepKind::AckExpiry, &ack_ctx)
        .unwrap();
    assert_eq!(ack_outcome.claimed_count, 1);
    assert_eq!(ack_outcome.enqueued.len(), 1);
    assert!(is_ack_timeout_alert(&ack_outcome.enqueued[0]));
    assert_eq!(
        store
            .get_message(&sid("alice"), ack_msg.id)
            .unwrap()
            .ack_expiry_alert_sent_at,
        Some(ts(17_000))
    );
    assert_eq!(
        store
            .claim_and_enqueue_due_alerts(AlertSweepKind::AckExpiry, &ack_ctx)
            .unwrap()
            .claimed_count,
        0
    );
}

fn contract_session_epoch_and_activity_refresh<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();

    // 1. Dynamic session starts at epoch 1, preserves epoch on refresh, increments on reclaim,
    //    and deletes superseded mcp_sessions rows for that session_id while keeping peers intact.
    let first = store
        .register(register_input("worker", Harness::Codex, "sec-1", 1_000, 60))
        .unwrap();
    assert_eq!(first.session.session_epoch, 1);

    let bystander = store
        .register(register_input(
            "peer",
            Harness::Antigravity,
            "sec-p",
            1_000,
            60,
        ))
        .unwrap();
    assert_eq!(bystander.session.session_epoch, 1);

    for (mcp_id, target, epoch) in [
        ("mcp-worker-old", sid("worker"), 1),
        ("mcp-peer", sid("peer"), 1),
    ] {
        store
            .save_mcp_session(&StoredMcpSession {
                mcp_session_id: mcp_id.to_owned(),
                initialize_params_json: "{}".to_owned(),
                bound_session_id: Some(target),
                session_epoch: epoch,
                updated_at_ms: ts(1_000),
            })
            .unwrap();
    }

    let refreshed = store
        .register(RegisterInput {
            provided_secret: Some(first.session_secret.clone()),
            ..register_input("worker", Harness::Codex, "sec-unused", 2_000, 60)
        })
        .unwrap();
    assert_eq!(refreshed.session.session_epoch, 1);
    assert!(store.load_mcp_session("mcp-worker-old").unwrap().is_some());

    let reclaimed = store
        .register(register_input(
            "worker",
            Harness::OpenCode,
            "sec-2",
            100_000,
            60,
        ))
        .unwrap();
    assert!(reclaimed.created);
    assert_eq!(reclaimed.session.session_epoch, 2);
    assert!(
        store.load_mcp_session("mcp-worker-old").unwrap().is_none(),
        "reclaiming an expired session must delete superseded mcp_sessions rows"
    );
    assert!(
        store.load_mcp_session("mcp-peer").unwrap().is_some(),
        "reclaiming worker must not delete unrelated peer mcp_sessions rows"
    );

    // 2. Dormant static-identity seeding starts at epoch 0 so first real registration lands cleanly
    //    on epoch 1, while live static takeover AND expired/exited static reclamation increment
    //    session_epoch and delete superseded mcp_sessions rows.
    let bot_secret = sec("bot-static-secret");
    let bot_dormant_policy = StaticIdentityPolicy {
        secret: bot_secret.clone(),
        allow_takeover: true,
        dormant_seed: true,
    };
    let bot_policy = StaticIdentityPolicy {
        secret: bot_secret.clone(),
        allow_takeover: true,
        dormant_seed: false,
    };
    let bot_locked_policy = StaticIdentityPolicy {
        secret: bot_secret.clone(),
        allow_takeover: false,
        dormant_seed: false,
    };
    let seeded = store
        .register(RegisterInput {
            provided_secret: Some(bot_secret.clone()),
            static_identity: Some(bot_dormant_policy),
            ..register_input("bot", Harness::Codex, "ignored", 100_000, 60)
        })
        .unwrap();
    assert_eq!(seeded.session.session_epoch, 0);
    assert!(store.mark_session_exited(&sid("bot"), ts(100_000)).unwrap());

    let first_real = store
        .register(RegisterInput {
            provided_secret: Some(bot_secret.clone()),
            static_identity: Some(bot_policy.clone()),
            ..register_input("bot", Harness::ClaudeCode, "ignored", 101_000, 60)
        })
        .unwrap();
    assert_eq!(
        first_real.session.session_epoch, 1,
        "first real registration of a dormant seeded static identity must land on epoch 1"
    );
    assert!(!first_real.superseded_existing);

    store
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: "mcp-bot-old".to_owned(),
            initialize_params_json: "{}".to_owned(),
            bound_session_id: Some(sid("bot")),
            session_epoch: 1,
            updated_at_ms: ts(101_000),
        })
        .unwrap();

    let taken_over = store
        .register(RegisterInput {
            provided_secret: Some(bot_secret.clone()),
            has_active_listener: true,
            static_identity: Some(bot_policy),
            ..register_input("bot", Harness::Codex, "ignored", 102_000, 60)
        })
        .unwrap();
    assert!(taken_over.superseded_existing);
    assert_eq!(taken_over.session.session_epoch, 2);
    assert!(
        store.load_mcp_session("mcp-bot-old").unwrap().is_none(),
        "static-identity takeover must delete superseded mcp_sessions rows"
    );

    // Expired/exited static-identity reclamation by a new connection (even with allow_takeover=false)
    // must also increment session_epoch and delete superseded mcp_sessions rows.
    store
        .save_mcp_session(&StoredMcpSession {
            mcp_session_id: "mcp-bot-epoch2".to_owned(),
            initialize_params_json: "{}".to_owned(),
            bound_session_id: Some(sid("bot")),
            session_epoch: 2,
            updated_at_ms: ts(102_000),
        })
        .unwrap();
    let reclaimed_expired_static = store
        .register(RegisterInput {
            provided_secret: Some(bot_secret),
            has_active_listener: false,
            static_identity: Some(bot_locked_policy),
            ..register_input("bot", Harness::OpenCode, "ignored", 200_000, 60)
        })
        .unwrap();
    assert!(reclaimed_expired_static.superseded_existing);
    assert_eq!(reclaimed_expired_static.session.session_epoch, 3);
    assert!(
        store.load_mcp_session("mcp-bot-epoch2").unwrap().is_none(),
        "reclaiming an expired static identity must delete superseded mcp_sessions rows"
    );

    // 3. send_message, ack_message, and revoke_message advance last_seen_at = MAX(last_seen_at, now)
    //    past ttl_seconds and clear exited_at for the acting session.
    store
        .register(RegisterInput {
            mode: RegisterMode::SendOnly,
            ..register_input("sender", Harness::Codex, "sec-s", 10_000, 60)
        })
        .unwrap();
    store
        .register(RegisterInput {
            mode: RegisterMode::OnDemand,
            ..register_input("receiver", Harness::ClaudeCode, "sec-r", 10_000, 60)
        })
        .unwrap();

    // Mark both exited, then advance well past ttl_seconds (60s -> 120_000ms).
    assert!(
        store
            .mark_session_exited(&sid("sender"), ts(11_000))
            .unwrap()
    );
    assert!(
        store
            .mark_session_exited(&sid("receiver"), ts(11_000))
            .unwrap()
    );

    let sent = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: None,
            idempotency_key: Some(IdempotencyKey::parse("act-k1").unwrap()),
            body: "keepalive via send".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(120_000),
        })
        .unwrap()
        .message;
    let sender_after_send = store.get_session(&sid("sender")).unwrap().unwrap();
    assert_eq!(sender_after_send.last_seen_at, ts(120_000));
    assert_eq!(sender_after_send.exited_at, None);

    // Monotonicity: an older timestamp must never regress last_seen_at.
    let _dedup = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: None,
            idempotency_key: Some(IdempotencyKey::parse("act-k1").unwrap()),
            body: "keepalive via send".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(50_000),
        })
        .unwrap();
    assert_eq!(
        store
            .get_session(&sid("sender"))
            .unwrap()
            .unwrap()
            .last_seen_at,
        ts(120_000)
    );

    // ack_message refreshes receiver's last_seen_at and clears exited_at.
    store
        .ack_message(AckMessageInput {
            caller_session: sid("receiver"),
            message_id: sent.id,
            status: AckStatus::Accepted,
            note: None,
            now: ts(125_000),
        })
        .unwrap();
    let receiver_after_ack = store.get_session(&sid("receiver")).unwrap().unwrap();
    assert_eq!(receiver_after_ack.last_seen_at, ts(125_000));
    assert_eq!(receiver_after_ack.exited_at, None);

    // revoke_message refreshes sender's last_seen_at and clears exited_at.
    let revocable = store
        .send_message(SendMessageInput {
            from_session: sid("sender"),
            to_session: sid("receiver"),
            thread_id: None,
            idempotency_key: None,
            body: "will revoke".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(126_000),
        })
        .unwrap()
        .message;
    assert!(
        store
            .mark_session_exited(&sid("sender"), ts(127_000))
            .unwrap()
    );
    store
        .revoke_message(&sid("sender"), revocable.id, ts(130_000))
        .unwrap();
    let sender_after_revoke = store.get_session(&sid("sender")).unwrap().unwrap();
    assert_eq!(sender_after_revoke.last_seen_at, ts(130_000));
    assert_eq!(sender_after_revoke.exited_at, None);

    // Both sender and receiver remain visible in list_sessions at t = 150_000 (ttl = 60s).
    let active_ids: Vec<String> = store
        .list_sessions(ts(150_000), 60)
        .unwrap()
        .into_iter()
        .map(|p| p.session_id.as_str().to_owned())
        .collect();
    assert!(active_ids.contains(&"sender".to_owned()));
    assert!(active_ids.contains(&"receiver".to_owned()));
}

fn contract_closed_loop_unread_resolution_parity<S: BrokerStore>(make_store: fn() -> S) {
    use crate::core::{ResolvedOutboundState, ResolvedOutboundSummary};

    let mut store = make_store();
    store
        .register(register_input("alice", Harness::Codex, "sec-a", 1_000, 300))
        .unwrap();
    store
        .register(register_input(
            "bob",
            Harness::ClaudeCode,
            "sec-b",
            1_000,
            300,
        ))
        .unwrap();
    store
        .register(RegisterInput {
            mode: RegisterMode::SendOnly,
            ..register_input("send-only", Harness::Codex, "sec-s", 1_000, 300)
        })
        .unwrap();

    // 1. Silently delivered and silently revoked messages (never surfaced) emit zero resolutions.
    let silent_delivered = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("silent".to_owned()),
            idempotency_key: None,
            body: "silent read".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(10_000),
        })
        .unwrap()
        .message;
    let silent_revoked = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: None,
            idempotency_key: None,
            body: "silent revoke".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(11_000),
        })
        .unwrap()
        .message;
    store
        .revoke_message(&sid("alice"), silent_revoked.id, ts(12_000))
        .unwrap();
    store
        .drain_unread(&sid("bob"), ts(13_000), RedeliveryPolicy::DISABLED)
        .unwrap();

    // Marking already-delivered / already-revoked / foreign-owned / unknown IDs is a no-op.
    assert_eq!(
        store
            .mark_outbound_unread_surfaced(
                &sid("alice"),
                &[
                    silent_delivered.id,
                    silent_revoked.id,
                    MessageId::new(999_999).unwrap()
                ],
                ts(14_000),
            )
            .unwrap(),
        0
    );
    assert!(
        store
            .claim_resolved_outbound_unreads(&sid("alice"), ts(15_000))
            .unwrap()
            .is_empty()
    );

    // 2. Footer-surfaced pending messages: idempotent mark, ownership guard, deterministic order.
    let m_read = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("thread-1".to_owned()),
            idempotency_key: None,
            body: "surfaced read".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(20_000),
        })
        .unwrap()
        .message;
    let m_revoked = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: None,
            idempotency_key: None,
            body: "surfaced revoke".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(21_000),
        })
        .unwrap()
        .message;
    let m_still_pending = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: None,
            idempotency_key: None,
            body: "still pending".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(22_000),
        })
        .unwrap()
        .message;

    // Non-owner cannot mark alice's messages.
    assert_eq!(
        store
            .mark_outbound_unread_surfaced(&sid("bob"), &[m_read.id, m_revoked.id], ts(25_000))
            .unwrap(),
        0
    );
    // Owner marks with duplicate IDs -> deduplicated count and idempotent timestamp.
    assert_eq!(
        store
            .mark_outbound_unread_surfaced(
                &sid("alice"),
                &[m_read.id, m_read.id, m_revoked.id],
                ts(30_000),
            )
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .mark_outbound_unread_surfaced(&sid("alice"), &[m_read.id, m_revoked.id], ts(40_000))
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .get_message(&sid("alice"), m_read.id)
            .unwrap()
            .unread_surfaced_at,
        Some(ts(30_000))
    );

    // Still pending -> zero resolutions yet.
    assert!(
        store
            .claim_resolved_outbound_unreads(&sid("alice"), ts(41_000))
            .unwrap()
            .is_empty()
    );

    // Revoke m_revoked, drain m_read (and m_still_pending which wasn't surfaced!).
    store
        .revoke_message(&sid("alice"), m_revoked.id, ts(45_000))
        .unwrap();
    store
        .drain_unread(&sid("bob"), ts(122_500), RedeliveryPolicy::DISABLED)
        .unwrap();

    // Read-only `query` reflects unread_surfaced_at without consuming unread_resolved_notified_at.
    let alice_id = sid("alice");
    let query_ctx = StorageQueryContext::new(ts(123_000), 300).with_caller(Some(&alice_id));
    let QueryResponse::Messages(rows) = store
        .query(
            &Query {
                sort: Some(QuerySort::IdAsc),
                ..Query::messages(MessageFilter {
                    from_session: Some("alice".to_owned()),
                    ..MessageFilter::default()
                })
            },
            &query_ctx,
        )
        .unwrap()
    else {
        panic!("expected Messages response");
    };
    let read_row = rows.iter().find(|r| r.id == m_read.id).unwrap();
    assert_eq!(read_row.unread_surfaced_at, Some(ts(30_000)));
    assert_eq!(read_row.unread_resolved_notified_at, None);
    let unsurfaced_row = rows.iter().find(|r| r.id == m_still_pending.id).unwrap();
    assert_eq!(unsurfaced_row.unread_surfaced_at, None);

    // Atomic one-time resolution claim returns m_read (after 102s) and m_revoked in id ASC order.
    let claimed = store
        .claim_resolved_outbound_unreads(&sid("alice"), ts(125_000))
        .unwrap();
    assert_eq!(
        claimed,
        vec![
            ResolvedOutboundSummary {
                message_id: m_read.id,
                to_session: sid("bob"),
                thread_id: Some("thread-1".to_owned()),
                state: ResolvedOutboundState::Delivered,
                waited_seconds: Some(102),
            },
            ResolvedOutboundSummary {
                message_id: m_revoked.id,
                to_session: sid("bob"),
                thread_id: None,
                state: ResolvedOutboundState::Revoked,
                waited_seconds: None,
            },
        ]
    );
    assert_eq!(
        store
            .get_message(&sid("alice"), m_read.id)
            .unwrap()
            .unread_resolved_notified_at,
        Some(ts(125_000))
    );
    // Second claim is strictly empty.
    assert!(
        store
            .claim_resolved_outbound_unreads(&sid("alice"), ts(126_000))
            .unwrap()
            .is_empty()
    );

    // 3. `claim_and_enqueue_due_alerts`: enqueued UnreadTimeout marks surfaced; suppressed does not;
    //    AckExpiry does not.
    let m_alerted = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("alerted".to_owned()),
            idempotency_key: None,
            body: "will alert".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: Some(ts(150_000)),
            now: ts(130_000),
        })
        .unwrap()
        .message;
    let m_suppressed = store
        .send_message(SendMessageInput {
            from_session: sid("send-only"),
            to_session: sid("bob"),
            thread_id: None,
            idempotency_key: None,
            body: "suppressed sender".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: Some(ts(150_000)),
            now: ts(130_000),
        })
        .unwrap()
        .message;

    let listeners = BTreeSet::new();
    let sweep = store
        .claim_and_enqueue_due_alerts(
            AlertSweepKind::UnreadTimeout,
            &AlertSweepContext {
                now: ts(160_000),
                limit: 10,
                session_ttl_seconds: 300,
                active_listeners: &listeners,
            },
        )
        .unwrap();
    assert_eq!(sweep.enqueued.len(), 1);
    assert_eq!(sweep.suppressed.len(), 1);
    assert_eq!(
        store
            .get_message(&sid("alice"), m_alerted.id)
            .unwrap()
            .unread_surfaced_at,
        Some(ts(160_000))
    );
    assert_eq!(
        store
            .get_message(&sid("send-only"), m_suppressed.id)
            .unwrap()
            .unread_surfaced_at,
        None
    );

    store
        .drain_unread(&sid("bob"), ts(190_000), RedeliveryPolicy::DISABLED)
        .unwrap();
    let alerted_res = store
        .claim_resolved_outbound_unreads(&sid("alice"), ts(195_000))
        .unwrap();
    assert_eq!(
        alerted_res,
        vec![ResolvedOutboundSummary {
            message_id: m_alerted.id,
            to_session: sid("bob"),
            thread_id: Some("alerted".to_owned()),
            state: ResolvedOutboundState::Delivered,
            waited_seconds: Some(60),
        }]
    );
    assert!(
        store
            .claim_resolved_outbound_unreads(&sid("send-only"), ts(195_000))
            .unwrap()
            .is_empty()
    );

    // 4. `redeliver_on_ack_timeout` interaction preserves exact-once invariants in both
    //    claimed-before-redelivery and claimed-after-redelivery orderings.
    let redeliver_policy = RedeliveryPolicy {
        redeliver_on_ack_timeout: true,
        max_delivery_attempts: 3,
    };
    let m_redeliv_claimed = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("lease-1".to_owned()),
            idempotency_key: None,
            body: "lease claimed first".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(200_000),
        })
        .unwrap()
        .message;
    let m_redeliv_unclaimed = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("lease-2".to_owned()),
            idempotency_key: None,
            body: "lease claimed after redelivery".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(200_000),
        })
        .unwrap()
        .message;
    assert_eq!(
        store
            .mark_outbound_unread_surfaced(
                &sid("alice"),
                &[m_redeliv_claimed.id, m_redeliv_unclaimed.id],
                ts(205_000),
            )
            .unwrap(),
        2
    );

    // Deliver m_redeliv_claimed + m_redeliv_unclaimed at t=210_000 (lease expires at 220_000).
    let d1 = store
        .drain_unread(&sid("bob"), ts(210_000), redeliver_policy)
        .unwrap();
    assert_eq!(d1.len(), 2);

    // Claim resolution for both at t=212_000, then let lease expire and redeliver at t=225_000.
    let first_claim = store
        .claim_resolved_outbound_unreads(&sid("alice"), ts(212_000))
        .unwrap();
    assert_eq!(first_claim.len(), 2);
    assert_eq!(first_claim[0].waited_seconds, Some(10));

    let d2 = store
        .drain_unread(&sid("bob"), ts(225_000), redeliver_policy)
        .unwrap();
    assert_eq!(d2.len(), 2);
    assert_eq!(d2[0].delivery_attempts, 2);
    // Already notified -> redelivery must NOT re-emit `✅ Read`.
    assert!(
        store
            .claim_resolved_outbound_unreads(&sid("alice"), ts(226_000))
            .unwrap()
            .is_empty()
    );

    // Second redelivery scenario: never claimed before redelivery -> claims once after redelivery
    // with the updated delivery timestamp and zero duplicates afterwards.
    let m_late_claim = store
        .send_message(SendMessageInput {
            from_session: sid("alice"),
            to_session: sid("bob"),
            thread_id: Some("lease-late".to_owned()),
            idempotency_key: None,
            body: "claimed after redelivery".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(10),
            unread_alert_at: None,
            now: ts(230_000),
        })
        .unwrap()
        .message;
    assert_eq!(
        store
            .mark_outbound_unread_surfaced(&sid("alice"), &[m_late_claim.id], ts(232_000))
            .unwrap(),
        1
    );
    store
        .drain_unread(&sid("bob"), ts(235_000), redeliver_policy)
        .unwrap();
    // Redeliver at t=250_000 (lease expired at 245_000) before sender ever checked.
    store
        .drain_unread(&sid("bob"), ts(250_000), redeliver_policy)
        .unwrap();
    let late_claimed = store
        .claim_resolved_outbound_unreads(&sid("alice"), ts(251_000))
        .unwrap();
    assert_eq!(
        late_claimed,
        vec![ResolvedOutboundSummary {
            message_id: m_late_claim.id,
            to_session: sid("bob"),
            thread_id: Some("lease-late".to_owned()),
            state: ResolvedOutboundState::Delivered,
            waited_seconds: Some(20),
        }]
    );
    assert!(
        store
            .claim_resolved_outbound_unreads(&sid("alice"), ts(252_000))
            .unwrap()
            .is_empty()
    );
}

fn contract_federation_outbox_and_ingest_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    let node_a = NodeId::parse("laptop-1").unwrap();
    let node_b = NodeId::parse("laptop-2").unwrap();
    let relay = NodeId::parse("relay-1").unwrap();

    store
        .register(register_input(
            "hank",
            Harness::Codex,
            "sec-hank",
            1_000,
            60,
        ))
        .unwrap();
    store
        .register(register_input(
            "agnes",
            Harness::ClaudeCode,
            "sec-agnes",
            1_000,
            60,
        ))
        .unwrap();

    // 1. enqueue_federated_send persists QueuedForPeer mirror + outbox row without local to_session.
    let env_1 = EnvelopeId::from_timestamp_and_counter(ts(1_100), 1).unwrap();
    let first = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: Some("  sync  ".to_owned()),
            idempotency_key: Some(IdempotencyKey::parse("fed-idem-1").unwrap()),
            body: "hello across partition".to_owned(),
            metadata: BTreeMap::from([("priority".to_owned(), "high".to_owned())]),
            require_ack: true,
            ack_timeout_seconds: Some(45),
            unread_alert_at: Some(ts(10_000)),
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            envelope_id: env_1.clone(),
            payload_json: r#"{"kind":"message","body":"hello across partition"}"#.to_owned(),
            now: ts(1_100),
        })
        .unwrap();
    assert!(!first.deduplicated);
    assert_eq!(first.message.status, DeliveryStatus::QueuedForPeer);
    assert_eq!(first.message.thread_id.as_deref(), Some("sync"));
    assert_eq!(first.message.origin_node, Some(node_a.clone()));
    assert_eq!(first.message.origin_message_id, None);
    assert_eq!(first.message.envelope_id, Some(env_1.clone()));
    assert_eq!(first.message.ack_deadline_at_ms, None);
    assert_eq!(first.outbox.state, FederationOutboxState::Pending);
    assert_eq!(first.outbox.local_message_id, Some(first.message.id));
    assert_eq!(first.outbox.origin_message_id, Some(first.message.id));
    assert_eq!(first.outbox.attempts, 0);

    // Retry with same idempotency_key (even with a freshly generated envelope_id) deduplicates cleanly.
    let env_1_retry = EnvelopeId::from_timestamp_and_counter(ts(1_150), 2).unwrap();
    let dedup = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: Some("sync".to_owned()),
            idempotency_key: Some(IdempotencyKey::parse("fed-idem-1").unwrap()),
            body: "hello across partition".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(45),
            unread_alert_at: None,
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            envelope_id: env_1_retry,
            payload_json: r#"{"kind":"message","body":"hello across partition"}"#.to_owned(),
            now: ts(1_150),
        })
        .unwrap();
    assert!(dedup.deduplicated);
    assert_eq!(dedup.message, first.message);
    assert_eq!(dedup.outbox, first.outbox);

    // Conflicting idempotency_key payload returns IdempotencyConflict.
    let env_conflict = EnvelopeId::from_timestamp_and_counter(ts(1_160), 3).unwrap();
    let conflict = store.enqueue_federated_send(EnqueueFederatedSendInput {
        from_session: sid("hank"),
        to_session: sid("agnes@laptop-2"),
        thread_id: Some("sync".to_owned()),
        idempotency_key: Some(IdempotencyKey::parse("fed-idem-1").unwrap()),
        body: "different body".to_owned(),
        metadata: BTreeMap::new(),
        require_ack: true,
        ack_timeout_seconds: Some(45),
        unread_alert_at: None,
        origin_node: node_a.clone(),
        target_node: node_b.clone(),
        next_hop_node: node_b.clone(),
        envelope_id: env_conflict,
        payload_json: r#"{"kind":"message"}"#.to_owned(),
        now: ts(1_160),
    });
    assert!(matches!(
        conflict,
        Err(StorageError::Domain(
            DomainError::IdempotencyConflict { .. }
        ))
    ));

    // Duplicate (origin_node, envelope_id) without matching idempotency_key returns DuplicateEnvelope.
    let dup_env = store.enqueue_federated_send(EnqueueFederatedSendInput {
        from_session: sid("hank"),
        to_session: sid("agnes@laptop-2"),
        thread_id: None,
        idempotency_key: None,
        body: "duplicate envelope".to_owned(),
        metadata: BTreeMap::new(),
        require_ack: false,
        ack_timeout_seconds: None,
        unread_alert_at: None,
        origin_node: node_a.clone(),
        target_node: node_b.clone(),
        next_hop_node: node_b.clone(),
        envelope_id: env_1,
        payload_json: r#"{"kind":"message"}"#.to_owned(),
        now: ts(1_170),
    });
    assert!(matches!(
        dup_env,
        Err(StorageError::Domain(DomainError::DuplicateEnvelope { .. }))
    ));

    // QueuedForPeer rejects local ack_message with InvalidAckTransition.
    let bad_ack = store.ack_message(AckMessageInput {
        caller_session: sid("agnes@laptop-2"),
        message_id: first.message.id,
        status: AckStatus::Accepted,
        note: None,
        now: ts(1_180),
    });
    assert!(matches!(
        bad_ack,
        Err(StorageError::Domain(DomainError::InvalidAckTransition {
            delivery_state: DeliveryState::QueuedForPeer,
            ..
        }))
    ));

    // 2. Claim -> retry (with relay next-hop fallback) -> lease expiry -> relay custody -> destination confirmed.
    let claimed = store
        .claim_due_outbox_entries(&ClaimOutboxEntriesInput {
            next_hop_node: Some(node_b.clone()),
            now: ts(1_200),
            claim_lease_ms: 5_000,
            limit: 10,
        })
        .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, first.outbox.id);
    assert_eq!(claimed[0].next_attempt_at, ts(6_200));

    // Active claim lease prevents double-claim until lease expires.
    assert!(
        store
            .claim_due_outbox_entries(&ClaimOutboxEntriesInput {
                next_hop_node: Some(node_b.clone()),
                now: ts(6_199),
                claim_lease_ms: 5_000,
                limit: 10,
            })
            .unwrap()
            .is_empty()
    );

    // Retry switches next_hop_node to relay, increments attempts, and persists last_error.
    let retried = store
        .mark_outbox_retry(MarkOutboxRetryInput {
            outbox_id: first.outbox.id,
            next_attempt_at: ts(7_000),
            last_error: "  connection refused  ".to_owned(),
            next_hop_node: Some(relay.clone()),
            now: ts(1_500),
        })
        .unwrap();
    assert_eq!(retried.attempts, 1);
    assert_eq!(retried.next_hop_node, relay);
    assert_eq!(retried.next_attempt_at, ts(7_000));
    assert_eq!(retried.last_error.as_deref(), Some("connection refused"));

    // Not claimable before next_attempt_at, then claimable for relay at t=7_000.
    assert!(
        store
            .claim_due_outbox_entries(&ClaimOutboxEntriesInput {
                next_hop_node: Some(relay.clone()),
                now: ts(6_999),
                claim_lease_ms: 1_000,
                limit: 10,
            })
            .unwrap()
            .is_empty()
    );
    let claimed_relay = store
        .claim_due_outbox_entries(&ClaimOutboxEntriesInput {
            next_hop_node: Some(relay.clone()),
            now: ts(7_000),
            claim_lease_ms: 1_000,
            limit: 10,
        })
        .unwrap();
    assert_eq!(claimed_relay.len(), 1);

    // Relay acceptance (destination_confirmed=false) marks outbox Relayed while keeping message QueuedForPeer.
    let relayed = store
        .mark_outbox_delivered(MarkOutboxDeliveredInput {
            outbox_id: first.outbox.id,
            destination_confirmed: false,
            next_hop_node: None,
            now: ts(7_100),
        })
        .unwrap();
    assert_eq!(relayed.entry.state, FederationOutboxState::Relayed);
    assert_eq!(relayed.entry.last_error, None);
    assert_eq!(
        relayed.local_message.as_ref().unwrap().status,
        DeliveryStatus::QueuedForPeer
    );

    // Destination confirmation promotes Relayed -> Delivered and local message QueuedForPeer -> Pending.
    let confirmed = store
        .mark_outbox_delivered(MarkOutboxDeliveredInput {
            outbox_id: first.outbox.id,
            destination_confirmed: true,
            next_hop_node: None,
            now: ts(7_500),
        })
        .unwrap();
    assert_eq!(confirmed.entry.state, FederationOutboxState::Delivered);
    let promoted = confirmed.local_message.unwrap();
    assert_eq!(promoted.status, DeliveryStatus::Pending);
    assert_eq!(promoted.ack_deadline_at_ms, None);

    // Terminal outbox rejects subsequent retry/fail/deliver transitions.
    assert!(matches!(
        store.mark_outbox_retry(MarkOutboxRetryInput {
            outbox_id: first.outbox.id,
            next_attempt_at: ts(8_000),
            last_error: "late".to_owned(),
            next_hop_node: None,
            now: ts(7_600),
        }),
        Err(StorageError::Domain(
            DomainError::InvalidOutboxTransition { .. }
        ))
    ));
    assert!(matches!(
        store.mark_outbox_failed(MarkOutboxFailedInput {
            outbox_id: first.outbox.id,
            last_error: "late".to_owned(),
            now: ts(7_600),
        }),
        Err(StorageError::Domain(
            DomainError::InvalidOutboxTransition { .. }
        ))
    ));

    // 3. Local revoke of QueuedForPeer atomically revokes message and cancels outbox entry.
    let env_revoke = EnvelopeId::from_timestamp_and_counter(ts(8_000), 4).unwrap();
    let revocable = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: None,
            idempotency_key: None,
            body: "cancel before send".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            envelope_id: env_revoke,
            payload_json: r#"{"kind":"message"}"#.to_owned(),
            now: ts(8_000),
        })
        .unwrap();
    let revoked_msg = store
        .revoke_message(&sid("hank"), revocable.message.id, ts(8_100))
        .unwrap();
    assert_eq!(
        revoked_msg.status,
        DeliveryStatus::Revoked { at: ts(8_100) }
    );
    let cancelled_outbox = store
        .get_outbox_entry(revocable.outbox.id)
        .unwrap()
        .unwrap();
    assert_eq!(cancelled_outbox.state, FederationOutboxState::Cancelled);
    assert!(
        store
            .claim_due_outbox_entries(&ClaimOutboxEntriesInput {
                next_hop_node: Some(node_b.clone()),
                now: ts(9_000),
                claim_lease_ms: 1_000,
                limit: 10,
            })
            .unwrap()
            .is_empty()
    );

    // 4. mark_outbox_failed transitions Pending -> DeadLetter and stops future claims.
    let env_fail = EnvelopeId::from_timestamp_and_counter(ts(8_200), 5).unwrap();
    let doomed = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: None,
            idempotency_key: None,
            body: "policy denied".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            envelope_id: env_fail,
            payload_json: r#"{"kind":"message"}"#.to_owned(),
            now: ts(8_200),
        })
        .unwrap();
    let dead = store
        .mark_outbox_failed(MarkOutboxFailedInput {
            outbox_id: doomed.outbox.id,
            last_error: "403 policy denied".to_owned(),
            now: ts(8_300),
        })
        .unwrap();
    assert_eq!(dead.state, FederationOutboxState::DeadLetter);
    assert_eq!(dead.attempts, 1);
    assert_eq!(dead.last_error.as_deref(), Some("403 policy denied"));

    // 5. ingest_federated_message validates local target and deduplicates replays idempotently.
    let inbound_env = EnvelopeId::from_timestamp_and_counter(ts(9_000), 10).unwrap();
    let missing_target = store.ingest_federated_message(IngestFederatedMessageInput {
        origin_node: node_b.clone(),
        origin_message_id: Some(MessageId::new(77).unwrap()),
        envelope_id: inbound_env.clone(),
        from_session: sid("remote@laptop-2"),
        to_session: sid("nobody"),
        thread_id: Some("ops".to_owned()),
        body: "hi local".to_owned(),
        metadata: BTreeMap::new(),
        require_ack: false,
        ack_timeout_seconds: None,
        now: ts(9_000),
    });
    assert!(matches!(
        missing_target,
        Err(StorageError::Domain(
            DomainError::UnknownTargetSession { .. }
        ))
    ));

    let ingested = store
        .ingest_federated_message(IngestFederatedMessageInput {
            origin_node: node_b.clone(),
            origin_message_id: Some(MessageId::new(77).unwrap()),
            envelope_id: inbound_env.clone(),
            from_session: sid("remote@laptop-2"),
            to_session: sid("agnes"),
            thread_id: Some("ops".to_owned()),
            body: "hi local".to_owned(),
            metadata: BTreeMap::from([("tag".to_owned(), "fed".to_owned())]),
            require_ack: true,
            ack_timeout_seconds: Some(30),
            now: ts(9_000),
        })
        .unwrap();
    assert!(!ingested.deduplicated);
    assert_eq!(ingested.message.status, DeliveryStatus::Pending);
    assert_eq!(ingested.message.origin_node, Some(node_b.clone()));
    assert_eq!(
        ingested.message.origin_message_id,
        Some(MessageId::new(77).unwrap())
    );
    assert_eq!(ingested.message.envelope_id, Some(inbound_env.clone()));

    // Drain and ack the ingested message, then replay the exact same (origin_node, envelope_id):
    // replay must return deduplicated: true with the current delivered/acked state untouched!
    let drained = store
        .drain_unread(&sid("agnes"), ts(9_100), RedeliveryPolicy::DISABLED)
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].id, ingested.message.id);
    let acked = store
        .ack_message(AckMessageInput {
            caller_session: sid("agnes"),
            message_id: ingested.message.id,
            status: AckStatus::Finished,
            note: Some("done".to_owned()),
            now: ts(9_200),
        })
        .unwrap();

    let replay = store
        .ingest_federated_message(IngestFederatedMessageInput {
            origin_node: node_b.clone(),
            origin_message_id: Some(MessageId::new(77).unwrap()),
            envelope_id: inbound_env.clone(),
            from_session: sid("remote@laptop-2"),
            to_session: sid("agnes"),
            thread_id: Some("ops".to_owned()),
            body: "mutated replay body ignored".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(30),
            now: ts(9_300),
        })
        .unwrap();
    assert!(replay.deduplicated);
    assert_eq!(replay.message, acked);

    // Same envelope_id from a DIFFERENT origin_node is accepted independently.
    let diff_origin = store
        .ingest_federated_message(IngestFederatedMessageInput {
            origin_node: relay.clone(),
            origin_message_id: Some(MessageId::new(1).unwrap()),
            envelope_id: inbound_env,
            from_session: sid("other@relay-1"),
            to_session: sid("agnes"),
            thread_id: None,
            body: "independent origin namespace".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            now: ts(9_400),
        })
        .unwrap();
    assert!(!diff_origin.deduplicated);
    assert_ne!(diff_origin.message.id, ingested.message.id);

    // 6. Relay custody deduplication + non-destructive pull + peer-scoped ack.
    let relay_env_1 = EnvelopeId::from_timestamp_and_counter(ts(10_000), 20).unwrap();
    let relay_env_2 = EnvelopeId::from_timestamp_and_counter(ts(10_100), 21).unwrap();
    let r1 = store
        .enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
            envelope_kind: FederationEnvelopeKind::Message,
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(101).unwrap()),
            envelope_id: relay_env_1.clone(),
            payload_json: r#"{"seq":1}"#.to_owned(),
            now: ts(10_000),
        })
        .unwrap();
    assert!(!r1.deduplicated);
    assert_eq!(r1.entry.local_message_id, None);

    // Replay returns deduplicated: true without creating a new row.
    let r1_dup = store
        .enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
            envelope_kind: FederationEnvelopeKind::Message,
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(101).unwrap()),
            envelope_id: relay_env_1.clone(),
            payload_json: r#"{"seq":1}"#.to_owned(),
            now: ts(10_050),
        })
        .unwrap();
    assert!(r1_dup.deduplicated);
    assert_eq!(r1_dup.entry, r1.entry);

    // Different envelope_kind (Revoke) for same (origin_node, envelope_id, target_node) is distinct.
    let r1_revoke = store
        .enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
            envelope_kind: FederationEnvelopeKind::Revoke,
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(101).unwrap()),
            envelope_id: relay_env_1,
            payload_json: r#"{"kind":"revoke"}"#.to_owned(),
            now: ts(10_060),
        })
        .unwrap();
    assert!(!r1_revoke.deduplicated);

    // Envelope for another target_node (node_a) must never leak when node_b pulls.
    let r_other = store
        .enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
            envelope_kind: FederationEnvelopeKind::Message,
            target_node: node_a.clone(),
            next_hop_node: node_a.clone(),
            origin_node: node_b.clone(),
            origin_message_id: None,
            envelope_id: relay_env_2,
            payload_json: r#"{"for":"laptop-1"}"#.to_owned(),
            now: ts(10_100),
        })
        .unwrap();
    assert!(!r_other.deduplicated);

    // Back off r1 into the future: pull_relay_envelopes MUST still return it immediately on wake!
    store
        .mark_outbox_retry(MarkOutboxRetryInput {
            outbox_id: r1.entry.id,
            next_attempt_at: ts(999_000),
            last_error: "laptop asleep".to_owned(),
            next_hop_node: None,
            now: ts(10_200),
        })
        .unwrap();

    // Paginated pull (limit=1 -> cursor after_id -> page 2), non-destructive until acked.
    let page1 = store
        .pull_relay_envelopes(&PullRelayEnvelopesInput {
            target_node: node_b.clone(),
            after_id: None,
            limit: 1,
        })
        .unwrap();
    assert_eq!(page1.len(), 1);
    assert_eq!(page1[0].id, r1.entry.id);

    let page2 = store
        .pull_relay_envelopes(&PullRelayEnvelopesInput {
            target_node: node_b.clone(),
            after_id: Some(page1[0].id),
            limit: 10,
        })
        .unwrap();
    assert_eq!(page2.len(), 1);
    assert_eq!(page2[0].id, r1_revoke.entry.id);

    // Simulated crash before ack: re-pulling from None redelivers both rows safely!
    let repull = store
        .pull_relay_envelopes(&PullRelayEnvelopesInput {
            target_node: node_b.clone(),
            after_id: None,
            limit: 10,
        })
        .unwrap();
    assert_eq!(repull.len(), 2);

    // Peer node_a cannot ack node_b's outbox entries.
    let wrong_peer_ack = store
        .ack_relay_envelopes(AckRelayEnvelopesInput {
            target_node: node_a.clone(),
            outbox_ids: vec![r1.entry.id, r1_revoke.entry.id],
            now: ts(10_300),
        })
        .unwrap();
    assert_eq!(wrong_peer_ack, 0);

    // node_b acks both rows (with duplicate ID + unknown ID ignored cleanly) and retry is idempotent.
    let acked_count = store
        .ack_relay_envelopes(AckRelayEnvelopesInput {
            target_node: node_b.clone(),
            outbox_ids: vec![
                r1.entry.id,
                r1.entry.id,
                r1_revoke.entry.id,
                OutboxId::new(999_999).unwrap(),
            ],
            now: ts(10_300),
        })
        .unwrap();
    assert_eq!(acked_count, 2);
    assert_eq!(
        store
            .ack_relay_envelopes(AckRelayEnvelopesInput {
                target_node: node_b.clone(),
                outbox_ids: vec![r1.entry.id, r1_revoke.entry.id],
                now: ts(10_350),
            })
            .unwrap(),
        0
    );
    assert!(
        store
            .pull_relay_envelopes(&PullRelayEnvelopesInput {
                target_node: node_b,
                after_id: None,
                limit: 10,
            })
            .unwrap()
            .is_empty()
    );
    // node_a's buffered envelope remains untouched.
    assert_eq!(
        store
            .pull_relay_envelopes(&PullRelayEnvelopesInput {
                target_node: node_a,
                after_id: None,
                limit: 10,
            })
            .unwrap()
            .len(),
        1
    );
}

fn contract_federated_revoke_and_reverse_sync_parity<S: BrokerStore>(make_store: fn() -> S) {
    let mut store = make_store();
    let node_a = NodeId::parse("laptop-1").unwrap();
    let node_b = NodeId::parse("laptop-2").unwrap();
    let node_c = NodeId::parse("laptop-3").unwrap();
    let relay = NodeId::parse("relay-1").unwrap();

    for (name, secret) in [("hank", "sec-hank"), ("agnes", "sec-agnes")] {
        store
            .register(register_input(name, Harness::Codex, secret, 1_000, 3_600))
            .unwrap();
    }

    // 1. Pre-handoff `QueuedForPeer` revoke atomically cancels local message + outbox (`remote_revoke_queued: false`).
    let env_pre = EnvelopeId::from_timestamp_and_counter(ts(2_000), 1).unwrap();
    let pre = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: None,
            idempotency_key: None,
            body: "cancel before handoff".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            envelope_id: env_pre,
            payload_json: r#"{"kind":"message"}"#.to_owned(),
            now: ts(2_000),
        })
        .unwrap();
    let pre_revoked = store
        .revoke_message_with_routing(RevokeMessageInput {
            from_session: sid("hank"),
            message_id: pre.message.id,
            now: ts(2_100),
            remote_revoke_next_hop: Some(node_b.clone()),
            relayed_revoke_next_hop: Some(relay.clone()),
            paired_outbox_in_flight: false,
        })
        .unwrap();
    assert!(!pre_revoked.remote_revoke_queued);
    assert!(pre_revoked.revoke_outbox.is_none());
    assert_eq!(
        pre_revoked.message.status,
        DeliveryStatus::Revoked { at: ts(2_100) }
    );
    assert_eq!(
        store
            .get_outbox_entry(pre.outbox.id)
            .unwrap()
            .unwrap()
            .state,
        FederationOutboxState::Cancelled
    );

    // 2. Post-handoff `Relayed` revoke keeps `QueuedForPeer`, routes tombstone to relay first,
    //    and deduplicates repeated revoke calls cleanly.
    let env_relayed = EnvelopeId::from_timestamp_and_counter(ts(2_200), 2).unwrap();
    let relayed_send = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: None,
            idempotency_key: None,
            body: "buffered on relay".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            next_hop_node: relay.clone(),
            envelope_id: env_relayed.clone(),
            payload_json: r#"{"kind":"message"}"#.to_owned(),
            now: ts(2_200),
        })
        .unwrap();
    store
        .mark_outbox_delivered(MarkOutboxDeliveredInput {
            outbox_id: relayed_send.outbox.id,
            destination_confirmed: false,
            next_hop_node: Some(relay.clone()),
            now: ts(2_250),
        })
        .unwrap();
    let relayed_revoke_1 = store
        .revoke_message_with_routing(RevokeMessageInput {
            from_session: sid("hank"),
            message_id: relayed_send.message.id,
            now: ts(2_300),
            remote_revoke_next_hop: Some(node_b.clone()),
            relayed_revoke_next_hop: Some(relay.clone()),
            paired_outbox_in_flight: false,
        })
        .unwrap();
    assert!(relayed_revoke_1.remote_revoke_queued);
    assert_eq!(
        relayed_revoke_1.message.status,
        DeliveryStatus::QueuedForPeer
    );
    let revoke_entry = relayed_revoke_1.revoke_outbox.expect("tombstone enqueued");
    assert_eq!(revoke_entry.envelope_kind, FederationEnvelopeKind::Revoke);
    assert_eq!(revoke_entry.target_node, node_b);
    assert_eq!(revoke_entry.next_hop_node, relay);
    assert_eq!(revoke_entry.envelope_id, env_relayed);

    let relayed_revoke_2 = store
        .revoke_message_with_routing(RevokeMessageInput {
            from_session: sid("hank"),
            message_id: relayed_send.message.id,
            now: ts(2_350),
            remote_revoke_next_hop: Some(node_b.clone()),
            relayed_revoke_next_hop: Some(relay.clone()),
            paired_outbox_in_flight: false,
        })
        .unwrap();
    assert!(relayed_revoke_2.remote_revoke_queued);
    assert_eq!(
        relayed_revoke_2.revoke_outbox.as_ref().map(|e| e.id),
        Some(revoke_entry.id)
    );

    // Dead-lettering a `Revoke` row and re-invoking `revoke_message_with_routing` re-arms it to
    // `Pending` cleanly (F6).
    let dead_revoke = store
        .mark_outbox_failed(MarkOutboxFailedInput {
            outbox_id: revoke_entry.id,
            last_error: "temporary peer misconfig".to_owned(),
            now: ts(2_360),
        })
        .unwrap();
    assert_eq!(dead_revoke.state, FederationOutboxState::DeadLetter);
    let rearmed_revoke = store
        .revoke_message_with_routing(RevokeMessageInput {
            from_session: sid("hank"),
            message_id: relayed_send.message.id,
            now: ts(2_370),
            remote_revoke_next_hop: Some(node_b.clone()),
            relayed_revoke_next_hop: Some(relay.clone()),
            paired_outbox_in_flight: false,
        })
        .unwrap();
    let rearmed_entry = rearmed_revoke.revoke_outbox.expect("rearmed revoke row");
    assert_eq!(rearmed_entry.id, revoke_entry.id);
    assert_eq!(rearmed_entry.state, FederationOutboxState::Pending);
    assert_eq!(rearmed_entry.attempts, 0);
    assert_eq!(rearmed_entry.last_error, None);

    // Origin reconciliation confirms revocation, transitions `QueuedForPeer -> Revoked`, and settles
    // both the relayed `Message` outbox (`Cancelled`) and the `Revoke` outbox (`Delivered`).
    assert!(matches!(
        store.reconcile_origin_revoke(ReconcileOriginRevokeInput {
            local_node: node_a.clone(),
            reporting_node: Some(node_c.clone()),
            original_envelope_id: env_relayed.clone(),
            revoke_outbox_id: Some(revoke_entry.id),
            revoked_at: ts(2_400),
            now: ts(2_400),
        }),
        Err(StorageError::Domain(
            DomainError::SpoofedFederationOrigin { .. }
        ))
    ));
    let reconciled = store
        .reconcile_origin_revoke(ReconcileOriginRevokeInput {
            local_node: node_a.clone(),
            reporting_node: Some(node_b.clone()),
            original_envelope_id: env_relayed.clone(),
            revoke_outbox_id: Some(revoke_entry.id),
            revoked_at: ts(2_400),
            now: ts(2_400),
        })
        .unwrap();
    assert!(matches!(
        reconciled,
        ReconcileOriginRevokeStatus::Revoked(ref msg)
            if msg.id == relayed_send.message.id
                && msg.status == DeliveryStatus::Revoked { at: ts(2_400) }
    ));
    assert_eq!(
        store
            .get_outbox_entry(relayed_send.outbox.id)
            .unwrap()
            .unwrap()
            .state,
        FederationOutboxState::Cancelled
    );
    assert_eq!(
        store
            .get_outbox_entry(revoke_entry.id)
            .unwrap()
            .unwrap()
            .state,
        FederationOutboxState::Delivered
    );
    // Replay is idempotent.
    assert!(matches!(
        store
            .reconcile_origin_revoke(ReconcileOriginRevokeInput {
                local_node: node_a.clone(),
                reporting_node: Some(node_b.clone()),
                original_envelope_id: env_relayed,
                revoke_outbox_id: None,
                revoked_at: ts(2_450),
                now: ts(2_450),
            })
            .unwrap(),
        ReconcileOriginRevokeStatus::AlreadyRevoked(_)
    ));

    // 3. Post-handoff destination-`Pending` revoke + reverse DeliveryReceipt & Ack monotonic sync.
    let env_acked = EnvelopeId::from_timestamp_and_counter(ts(3_000), 3).unwrap();
    let acked_send = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: Some("deploy".to_owned()),
            idempotency_key: None,
            body: "needs ack".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(30),
            unread_alert_at: None,
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            envelope_id: env_acked.clone(),
            payload_json: r#"{"kind":"message"}"#.to_owned(),
            now: ts(3_000),
        })
        .unwrap();
    store
        .mark_outbox_delivered(MarkOutboxDeliveredInput {
            outbox_id: acked_send.outbox.id,
            destination_confirmed: true,
            next_hop_node: None,
            now: ts(3_050),
        })
        .unwrap();
    let pending_revoke = store
        .revoke_message_with_routing(RevokeMessageInput {
            from_session: sid("hank"),
            message_id: acked_send.message.id,
            now: ts(3_100),
            remote_revoke_next_hop: Some(node_b.clone()),
            relayed_revoke_next_hop: Some(relay.clone()),
            paired_outbox_in_flight: false,
        })
        .unwrap();
    assert!(pending_revoke.remote_revoke_queued);
    assert_eq!(pending_revoke.message.status, DeliveryStatus::Pending);
    let pending_revoke_outbox = pending_revoke.revoke_outbox.unwrap();
    assert_eq!(pending_revoke_outbox.next_hop_node, node_b);

    // Spoofed reverse receipt and ack from laptop-3 are rejected fail-closed.
    assert!(matches!(
        store.apply_federated_delivery_receipt(ApplyDeliveryReceiptInput {
            local_node: node_a.clone(),
            reporting_node: node_c.clone(),
            original_envelope_id: env_acked.clone(),
            revoke_outbox_id: None,
            delivered_at: ts(3_200),
            now: ts(3_210),
        }),
        Err(StorageError::Domain(
            DomainError::SpoofedFederationOrigin { .. }
        ))
    ));
    assert!(matches!(
        store.apply_federated_ack(ApplyFederatedAckInput {
            local_node: node_a.clone(),
            reporting_node: node_c,
            original_envelope_id: env_acked.clone(),
            ack_status: AckStatus::Accepted,
            ack_note: None,
            updated_at: ts(3_220),
            delivered_at: Some(ts(3_200)),
            now: ts(3_220),
        }),
        Err(StorageError::Domain(
            DomainError::SpoofedFederationOrigin { .. }
        ))
    ));

    // Legitimate reverse `DeliveryReceipt` with `revoke_outbox_id` atomically marks the racing
    // `Revoke` row `Delivered` and advances `Pending -> Delivered` with `ack_deadline_at_ms` (F4).
    let applied_receipt = store
        .apply_federated_delivery_receipt(ApplyDeliveryReceiptInput {
            local_node: node_a.clone(),
            reporting_node: node_b.clone(),
            original_envelope_id: env_acked.clone(),
            revoke_outbox_id: Some(pending_revoke_outbox.id),
            delivered_at: ts(3_200),
            now: ts(3_210),
        })
        .unwrap();
    assert!(matches!(
        applied_receipt,
        ApplyDeliveryReceiptStatus::Applied(ref msg)
            if msg.status == DeliveryStatus::Delivered { at: ts(3_200) }
                && msg.ack_deadline_at_ms == Some(ts(33_200))
                && msg.delivery_attempts == 1
    ));
    assert_eq!(
        store
            .get_outbox_entry(pending_revoke_outbox.id)
            .unwrap()
            .unwrap()
            .state,
        FederationOutboxState::Delivered
    );
    // Replay is idempotent.
    assert!(matches!(
        store
            .apply_federated_delivery_receipt(ApplyDeliveryReceiptInput {
                local_node: node_a.clone(),
                reporting_node: node_b.clone(),
                original_envelope_id: env_acked.clone(),
                revoke_outbox_id: None,
                delivered_at: ts(3_200),
                now: ts(3_215),
            })
            .unwrap(),
        ApplyDeliveryReceiptStatus::AlreadyApplied(_)
    ));
    // Late revoke confirmation NEVER regresses `Delivered -> Revoked`.
    assert!(matches!(
        store
            .reconcile_origin_revoke(ReconcileOriginRevokeInput {
                local_node: node_a.clone(),
                reporting_node: Some(node_b.clone()),
                original_envelope_id: env_acked.clone(),
                revoke_outbox_id: None,
                revoked_at: ts(3_218),
                now: ts(3_218),
            })
            .unwrap(),
        ReconcileOriginRevokeStatus::AlreadyDelivered { delivered_at, .. }
            if delivered_at == ts(3_200)
    ));

    // Reverse monotonic acks: Started -> duplicate/stale Accepted ignored -> Finished -> late Failed ignored.
    let ack_started = store
        .apply_federated_ack(ApplyFederatedAckInput {
            local_node: node_a.clone(),
            reporting_node: node_b.clone(),
            original_envelope_id: env_acked.clone(),
            ack_status: AckStatus::Started,
            ack_note: Some("running".to_owned()),
            updated_at: ts(3_300),
            delivered_at: Some(ts(3_200)),
            now: ts(3_305),
        })
        .unwrap();
    assert!(matches!(
        ack_started,
        ApplyFederatedAckStatus::Applied(ref msg)
            if msg.ack_state == AckState::Started
                && msg.ack_note.as_deref() == Some("running")
                && msg.ack_deadline_at_ms == Some(ts(33_300))
    ));
    assert!(matches!(
        store
            .apply_federated_ack(ApplyFederatedAckInput {
                local_node: node_a.clone(),
                reporting_node: node_b.clone(),
                original_envelope_id: env_acked.clone(),
                ack_status: AckStatus::Accepted,
                ack_note: Some("stale".to_owned()),
                updated_at: ts(3_250),
                delivered_at: Some(ts(3_200)),
                now: ts(3_310),
            })
            .unwrap(),
        ApplyFederatedAckStatus::Deduplicated(ref msg) if msg.ack_state == AckState::Started
    ));
    let ack_finished = store
        .apply_federated_ack(ApplyFederatedAckInput {
            local_node: node_a.clone(),
            reporting_node: node_b.clone(),
            original_envelope_id: env_acked.clone(),
            ack_status: AckStatus::Finished,
            ack_note: Some("deployed".to_owned()),
            updated_at: ts(3_400),
            delivered_at: Some(ts(3_200)),
            now: ts(3_405),
        })
        .unwrap();
    assert!(matches!(
        ack_finished,
        ApplyFederatedAckStatus::Applied(ref msg)
            if msg.ack_state == AckState::Finished
                && msg.ack_note.as_deref() == Some("deployed")
                && msg.ack_deadline_at_ms.is_none()
    ));
    assert!(matches!(
        store
            .apply_federated_ack(ApplyFederatedAckInput {
                local_node: node_a.clone(),
                reporting_node: node_b.clone(),
                original_envelope_id: env_acked,
                ack_status: AckStatus::Failed,
                ack_note: Some("late failure".to_owned()),
                updated_at: ts(3_500),
                delivered_at: Some(ts(3_200)),
                now: ts(3_505),
            })
            .unwrap(),
        ApplyFederatedAckStatus::Deduplicated(ref msg) if msg.ack_state == AckState::Finished
    ));

    // 4. Relay `cancel_relay_message_or_enqueue_revoke`: cancels buffered Pending vs forwards after Delivered.
    let relay_msg_pending = EnvelopeId::from_timestamp_and_counter(ts(4_000), 10).unwrap();
    let relay_buffered = store
        .enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
            envelope_kind: FederationEnvelopeKind::Message,
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(50).unwrap()),
            envelope_id: relay_msg_pending.clone(),
            payload_json: r#"{"body":"still buffered"}"#.to_owned(),
            now: ts(4_000),
        })
        .unwrap();
    let cancelled = store
        .cancel_relay_message_or_enqueue_revoke(RelayRevokeInput {
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            original_envelope_id: relay_msg_pending.clone(),
            revoke_envelope_id: relay_msg_pending.clone(),
            origin_message_id: Some(MessageId::new(50).unwrap()),
            payload_json: r#"{"action":"request"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: false,
            now: ts(4_100),
        })
        .unwrap();
    assert_eq!(
        cancelled,
        RelayRevokeStatus::CancelledBuffered {
            cancelled_outbox_id: relay_buffered.entry.id,
            deduplicated: false,
        }
    );
    let cancelled_replay = store
        .cancel_relay_message_or_enqueue_revoke(RelayRevokeInput {
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            original_envelope_id: relay_msg_pending.clone(),
            revoke_envelope_id: relay_msg_pending,
            origin_message_id: Some(MessageId::new(50).unwrap()),
            payload_json: r#"{"action":"request"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: false,
            now: ts(4_150),
        })
        .unwrap();
    assert_eq!(
        cancelled_replay,
        RelayRevokeStatus::CancelledBuffered {
            cancelled_outbox_id: relay_buffered.entry.id,
            deduplicated: true,
        }
    );

    // Relay revoke while buffered `Message` is in-flight/pulled-unacked cancels buffered `Message`
    // AND enqueues forward `Revoke`, and subsequent replay returns `EnqueuedForward { deduplicated: true }` (F1).
    let relay_msg_pulled = EnvelopeId::from_timestamp_and_counter(ts(4_160), 12).unwrap();
    let relay_pulled_row = store
        .enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
            envelope_kind: FederationEnvelopeKind::Message,
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(52).unwrap()),
            envelope_id: relay_msg_pulled.clone(),
            payload_json: r#"{"body":"pulled unacked"}"#.to_owned(),
            now: ts(4_160),
        })
        .unwrap();
    let pulled_revoked = store
        .cancel_relay_message_or_enqueue_revoke(RelayRevokeInput {
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            original_envelope_id: relay_msg_pulled.clone(),
            revoke_envelope_id: relay_msg_pulled.clone(),
            origin_message_id: Some(MessageId::new(52).unwrap()),
            payload_json: r#"{"action":"request"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: true,
            now: ts(4_170),
        })
        .unwrap();
    let forwarded_id = match pulled_revoked {
        RelayRevokeStatus::EnqueuedForward {
            ref entry,
            deduplicated: false,
        } => entry.id,
        other @ (RelayRevokeStatus::CancelledBuffered { .. }
        | RelayRevokeStatus::EnqueuedForward { .. }) => {
            panic!("expected EnqueuedForward for pulled message, got {other:?}")
        }
    };
    assert_eq!(
        store
            .get_outbox_entry(relay_pulled_row.entry.id)
            .unwrap()
            .unwrap()
            .state,
        FederationOutboxState::Cancelled
    );
    let pulled_replay = store
        .cancel_relay_message_or_enqueue_revoke(RelayRevokeInput {
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            original_envelope_id: relay_msg_pulled.clone(),
            revoke_envelope_id: relay_msg_pulled,
            origin_message_id: Some(MessageId::new(52).unwrap()),
            payload_json: r#"{"action":"request"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: false,
            now: ts(4_180),
        })
        .unwrap();
    assert!(matches!(
        pulled_replay,
        RelayRevokeStatus::EnqueuedForward {
            ref entry,
            deduplicated: true,
        } if entry.id == forwarded_id
    ));

    let relay_msg_delivered = EnvelopeId::from_timestamp_and_counter(ts(4_200), 11).unwrap();
    let relay_done = store
        .enqueue_relay_envelope(EnqueueRelayEnvelopeInput {
            envelope_kind: FederationEnvelopeKind::Message,
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(51).unwrap()),
            envelope_id: relay_msg_delivered.clone(),
            payload_json: r#"{"body":"already pulled"}"#.to_owned(),
            now: ts(4_200),
        })
        .unwrap();
    store
        .mark_outbox_delivered(MarkOutboxDeliveredInput {
            outbox_id: relay_done.entry.id,
            destination_confirmed: true,
            next_hop_node: None,
            now: ts(4_250),
        })
        .unwrap();
    let forwarded = store
        .cancel_relay_message_or_enqueue_revoke(RelayRevokeInput {
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            original_envelope_id: relay_msg_delivered.clone(),
            revoke_envelope_id: relay_msg_delivered,
            origin_message_id: Some(MessageId::new(51).unwrap()),
            payload_json: r#"{"action":"request"}"#.to_owned(),
            buffered_message_in_flight_or_pulled: false,
            now: ts(4_300),
        })
        .unwrap();
    assert!(matches!(
        forwarded,
        RelayRevokeStatus::EnqueuedForward {
            ref entry,
            deduplicated: false
        } if entry.envelope_kind == FederationEnvelopeKind::Revoke && entry.target_node == node_b
    ));

    // 5. Destination `drain_unread_with_reverse_sync`, `drain_matching_reply_with_reverse_sync`,
    //    `ack_message_with_reverse_sync`, and `apply_remote_revoke_request` (revoke + delivered race).
    let reverse_ctx = ReverseSyncContext {
        local_node: node_b.clone(),
        peer_next_hops: BTreeMap::from([(node_a.clone(), relay.clone())]),
        default_relay: Some(relay.clone()),
        envelope_seed: [7, 6, 5, 4, 3, 2, 1, 0, 9, 8],
    };

    let in_env_1 = EnvelopeId::from_timestamp_and_counter(ts(5_000), 20).unwrap();
    let in_env_2 = EnvelopeId::from_timestamp_and_counter(ts(5_010), 21).unwrap();
    let in_env_reply = EnvelopeId::from_timestamp_and_counter(ts(5_020), 22).unwrap();
    let in_msg_1 = store
        .ingest_federated_message(IngestFederatedMessageInput {
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(60).unwrap()),
            envelope_id: in_env_1.clone(),
            from_session: sid("hank@laptop-1"),
            to_session: sid("agnes"),
            thread_id: None,
            body: "revoke me before drain".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            now: ts(5_000),
        })
        .unwrap()
        .message;
    let in_msg_2 = store
        .ingest_federated_message(IngestFederatedMessageInput {
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(61).unwrap()),
            envelope_id: in_env_2.clone(),
            from_session: sid("hank@laptop-1"),
            to_session: sid("agnes"),
            thread_id: Some("work".to_owned()),
            body: "drain and ack me".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: true,
            ack_timeout_seconds: Some(60),
            now: ts(5_010),
        })
        .unwrap()
        .message;
    // Also enqueue one local message to ensure reverse sync skips local messages.
    let local_msg = store
        .send_message(SendMessageInput {
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: None,
            idempotency_key: None,
            body: "local only".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            now: ts(5_015),
        })
        .unwrap()
        .message;

    // Destination revokes unread `in_msg_1` directly (`enqueue_reverse_confirm = false`), then a
    // fallback relayed replay (`enqueue_reverse_confirm = true`) hits `AlreadyRevoked` and enqueues
    // a reverse `Revoke (Confirm)` (F2), and a second replay reuses that `Pending` row without
    // outbox amplification (F5).
    let confirm_env_1 = EnvelopeId::from_timestamp_and_counter(ts(5_050), 30).unwrap();
    let confirm_env_2 = EnvelopeId::from_timestamp_and_counter(ts(5_055), 32).unwrap();
    let confirm_env_3 = EnvelopeId::from_timestamp_and_counter(ts(5_060), 33).unwrap();
    let dest_revoked = store
        .apply_remote_revoke_request(ApplyRemoteRevokeRequestInput {
            origin_node: node_a.clone(),
            original_envelope_id: in_env_1.clone(),
            now: ts(5_050),
            reverse_reply: Some(ReverseRevokeReplyConfig {
                local_node: node_b.clone(),
                next_hop_node: node_a.clone(),
                reverse_envelope_id: confirm_env_1,
                enqueue_reverse_confirm: false,
            }),
        })
        .unwrap();
    assert!(matches!(
        dest_revoked,
        ApplyRemoteRevokeStatus::Revoked {
            ref message,
            reverse_outbox: None,
        } if message.id == in_msg_1.id
            && message.status == DeliveryStatus::Revoked { at: ts(5_050) }
    ));
    let relayed_replay = store
        .apply_remote_revoke_request(ApplyRemoteRevokeRequestInput {
            origin_node: node_a.clone(),
            original_envelope_id: in_env_1.clone(),
            now: ts(5_055),
            reverse_reply: Some(ReverseRevokeReplyConfig {
                local_node: node_b.clone(),
                next_hop_node: relay.clone(),
                reverse_envelope_id: confirm_env_2,
                enqueue_reverse_confirm: true,
            }),
        })
        .unwrap();
    let confirm_outbox_id = match relayed_replay {
        ApplyRemoteRevokeStatus::AlreadyRevoked {
            ref message,
            reverse_outbox: Some(ref outbox),
        } => {
            assert_eq!(message.id, in_msg_1.id);
            assert_eq!(outbox.envelope_kind, FederationEnvelopeKind::Revoke);
            assert_eq!(outbox.origin_node, node_b);
            assert_eq!(outbox.target_node, node_a);
            assert_eq!(outbox.next_hop_node, relay);
            outbox.id
        }
        other @ (ApplyRemoteRevokeStatus::Revoked { .. }
        | ApplyRemoteRevokeStatus::AlreadyRevoked { .. }
        | ApplyRemoteRevokeStatus::AlreadyDelivered { .. }
        | ApplyRemoteRevokeStatus::NotFound) => {
            panic!("expected AlreadyRevoked with reverse confirm, got {other:?}")
        }
    };
    // Replaying again with a fresh envelope_id reuses `confirm_outbox_id` instead of amplifying outbox!
    let relayed_replay_dup = store
        .apply_remote_revoke_request(ApplyRemoteRevokeRequestInput {
            origin_node: node_a.clone(),
            original_envelope_id: in_env_1,
            now: ts(5_060),
            reverse_reply: Some(ReverseRevokeReplyConfig {
                local_node: node_b.clone(),
                next_hop_node: relay.clone(),
                reverse_envelope_id: confirm_env_3,
                enqueue_reverse_confirm: true,
            }),
        })
        .unwrap();
    assert!(matches!(
        relayed_replay_dup,
        ApplyRemoteRevokeStatus::AlreadyRevoked {
            reverse_outbox: Some(ref outbox),
            ..
        } if outbox.id == confirm_outbox_id
    ));

    // Drain `agnes`: delivers `in_msg_2` + `local_msg`, enqueues ONLY 1 reverse `DeliveryReceipt`.
    let drained = store
        .drain_unread_with_reverse_sync(
            &sid("agnes"),
            ts(5_100),
            RedeliveryPolicy::DISABLED,
            Some(&reverse_ctx),
        )
        .unwrap();
    assert_eq!(
        drained.delivered.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![in_msg_2.id, local_msg.id]
    );
    assert_eq!(drained.reverse_outbox.len(), 1);
    assert_eq!(
        drained.reverse_outbox[0].envelope_kind,
        FederationEnvelopeKind::DeliveryReceipt
    );
    assert_eq!(drained.reverse_outbox[0].origin_node, node_b);
    assert_eq!(drained.reverse_outbox[0].target_node, node_a);
    assert_eq!(drained.reverse_outbox[0].next_hop_node, relay);

    // Racing revoke on already-delivered `in_msg_2` leaves it intact and reuses the existing
    // `Pending` reverse `DeliveryReceipt` created by `drain_unread_with_reverse_sync` (F5).
    let race_receipt_env = EnvelopeId::from_timestamp_and_counter(ts(5_150), 31).unwrap();
    let raced = store
        .apply_remote_revoke_request(ApplyRemoteRevokeRequestInput {
            origin_node: node_a.clone(),
            original_envelope_id: in_env_2,
            now: ts(5_150),
            reverse_reply: Some(ReverseRevokeReplyConfig {
                local_node: node_b.clone(),
                next_hop_node: relay.clone(),
                reverse_envelope_id: race_receipt_env,
                enqueue_reverse_confirm: false,
            }),
        })
        .unwrap();
    assert!(matches!(
        raced,
        ApplyRemoteRevokeStatus::AlreadyDelivered {
            ref message,
            delivered_at,
            reverse_outbox: Some(ref outbox),
        } if message.id == in_msg_2.id
            && delivered_at == ts(5_100)
            && outbox.id == drained.reverse_outbox[0].id
            && outbox.envelope_kind == FederationEnvelopeKind::DeliveryReceipt
    ));

    // Acking `in_msg_2` enqueues a reverse `Ack` outbox row; acking `local_msg` enqueues none.
    let remote_ack = store
        .ack_message_with_reverse_sync(
            AckMessageInput {
                caller_session: sid("agnes"),
                message_id: in_msg_2.id,
                status: AckStatus::Finished,
                note: Some("complete".to_owned()),
                now: ts(5_200),
            },
            Some(&reverse_ctx),
        )
        .unwrap();
    let ack_outbox = remote_ack
        .reverse_outbox
        .expect("remote ack must enqueue reverse outbox");
    assert_eq!(ack_outbox.envelope_kind, FederationEnvelopeKind::Ack);
    assert_eq!(ack_outbox.origin_node, node_b);
    assert_eq!(ack_outbox.target_node, node_a);

    let local_ack = store
        .ack_message_with_reverse_sync(
            AckMessageInput {
                caller_session: sid("agnes"),
                message_id: local_msg.id,
                status: AckStatus::Accepted,
                note: None,
                now: ts(5_210),
            },
            Some(&reverse_ctx),
        )
        .unwrap();
    assert!(local_ack.reverse_outbox.is_none());

    // `drain_matching_reply_with_reverse_sync` atomically enqueues a reverse `DeliveryReceipt`.
    let in_reply = store
        .ingest_federated_message(IngestFederatedMessageInput {
            origin_node: node_a.clone(),
            origin_message_id: Some(MessageId::new(62).unwrap()),
            envelope_id: in_env_reply,
            from_session: sid("hank@laptop-1"),
            to_session: sid("agnes"),
            thread_id: Some("sync-reply".to_owned()),
            body: "here is the reply".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            now: ts(5_300),
        })
        .unwrap()
        .message;
    let claimed_reply = store
        .drain_matching_reply_with_reverse_sync(
            &sid("agnes"),
            &sid("hank@laptop-1"),
            Some("sync-reply"),
            ts(5_250),
            ts(5_310),
            RedeliveryPolicy::DISABLED,
            Some(&reverse_ctx),
        )
        .unwrap();
    assert_eq!(
        claimed_reply.reply.as_ref().map(|m| m.id),
        Some(in_reply.id)
    );
    let reply_receipt = claimed_reply
        .reverse_outbox
        .expect("remote reply claim must enqueue reverse delivery receipt");
    assert_eq!(
        reply_receipt.envelope_kind,
        FederationEnvelopeKind::DeliveryReceipt
    );
    assert_eq!(reply_receipt.target_node, node_a);

    // 6. Origin in-flight revoke (`paired_outbox_in_flight: true`) + aborted send settlement +
    //    fallback relay retargeting of paired `Pending` `Revoke` row (F1).
    let env_inflight_abort = EnvelopeId::from_timestamp_and_counter(ts(6_000), 40).unwrap();
    let inflight_abort = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: None,
            idempotency_key: None,
            body: "abort while in flight".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            origin_node: node_a.clone(),
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            envelope_id: env_inflight_abort,
            payload_json: r#"{"kind":"message"}"#.to_owned(),
            now: ts(6_000),
        })
        .unwrap();
    let inflight_rev = store
        .revoke_message_with_routing(RevokeMessageInput {
            from_session: sid("hank"),
            message_id: inflight_abort.message.id,
            now: ts(6_050),
            remote_revoke_next_hop: Some(node_b.clone()),
            relayed_revoke_next_hop: Some(relay.clone()),
            paired_outbox_in_flight: true,
        })
        .unwrap();
    assert!(inflight_rev.remote_revoke_queued);
    assert_eq!(inflight_rev.message.status, DeliveryStatus::QueuedForPeer);
    let inflight_rev_entry = inflight_rev.revoke_outbox.unwrap();
    let settled = store
        .settle_aborted_send_with_queued_revoke(inflight_abort.outbox.id, ts(6_100))
        .unwrap()
        .expect("aborted in-flight send with queued revoke must settle locally");
    assert_eq!(settled.status, DeliveryStatus::Revoked { at: ts(6_100) });
    assert_eq!(
        store
            .get_outbox_entry(inflight_abort.outbox.id)
            .unwrap()
            .unwrap()
            .state,
        FederationOutboxState::Cancelled
    );
    assert_eq!(
        store
            .get_outbox_entry(inflight_rev_entry.id)
            .unwrap()
            .unwrap()
            .state,
        FederationOutboxState::Cancelled
    );

    let env_inflight_relay = EnvelopeId::from_timestamp_and_counter(ts(6_200), 41).unwrap();
    let inflight_relay = store
        .enqueue_federated_send(EnqueueFederatedSendInput {
            from_session: sid("hank"),
            to_session: sid("agnes@laptop-2"),
            thread_id: None,
            idempotency_key: None,
            body: "fallback to relay while in flight".to_owned(),
            metadata: BTreeMap::new(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
            origin_node: node_a,
            target_node: node_b.clone(),
            next_hop_node: node_b.clone(),
            envelope_id: env_inflight_relay,
            payload_json: r#"{"kind":"message"}"#.to_owned(),
            now: ts(6_200),
        })
        .unwrap();
    let inflight_relay_rev = store
        .revoke_message_with_routing(RevokeMessageInput {
            from_session: sid("hank"),
            message_id: inflight_relay.message.id,
            now: ts(6_250),
            remote_revoke_next_hop: Some(node_b.clone()),
            relayed_revoke_next_hop: Some(relay.clone()),
            paired_outbox_in_flight: true,
        })
        .unwrap();
    let inflight_relay_rev_entry = inflight_relay_rev.revoke_outbox.unwrap();
    assert_eq!(inflight_relay_rev_entry.next_hop_node, node_b);
    let relayed_outcome = store
        .mark_outbox_delivered(MarkOutboxDeliveredInput {
            outbox_id: inflight_relay.outbox.id,
            destination_confirmed: false,
            next_hop_node: Some(relay.clone()),
            now: ts(6_300),
        })
        .unwrap();
    assert_eq!(relayed_outcome.entry.next_hop_node, relay);
    assert_eq!(
        store
            .get_outbox_entry(inflight_relay_rev_entry.id)
            .unwrap()
            .unwrap()
            .next_hop_node,
        relay,
        "paired Pending Revoke row must be retargeted to fallback relay that accepted custody"
    );
}

fn make_in_memory_store() -> InMemoryStore {
    InMemoryStore::new()
}

fn make_sqlite_in_memory_store() -> SqliteStore {
    SqliteStore::open_in_memory().unwrap()
}

#[test]
fn in_memory_store_satisfies_broker_store_contract() {
    run_broker_store_contract(make_in_memory_store);
}

#[test]
fn sqlite_in_memory_store_satisfies_broker_store_contract() {
    run_broker_store_contract(make_sqlite_in_memory_store);
}
