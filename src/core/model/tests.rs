#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use crate::core::harness::Harness;

use super::*;

#[test]
fn client_vendor_serializes_canonical_string_labels_and_parses_aliases() {
    let cases = [
        (ClientVendor::Known(Harness::Antigravity), "\"antigravity\""),
        (ClientVendor::Known(Harness::ClaudeCode), "\"claude-code\""),
        (ClientVendor::Known(Harness::Codex), "\"codex\""),
        (ClientVendor::Known(Harness::Grok), "\"grok\""),
        (ClientVendor::Known(Harness::OpenCode), "\"opencode\""),
        (ClientVendor::Other("custom".to_owned()), "\"custom\""),
    ];

    for (vendor, expected_json) in cases {
        let encoded = serde_json::to_string(&vendor).unwrap();
        assert_eq!(encoded, expected_json);
        let decoded: ClientVendor = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, vendor);
    }

    let alias: ClientVendor = serde_json::from_str("\"open-code\"").unwrap();
    assert_eq!(alias, ClientVendor::Known(Harness::OpenCode));
    let agy_alias: ClientVendor = serde_json::from_str("\"agy\"").unwrap();
    assert_eq!(agy_alias, ClientVendor::Known(Harness::Antigravity));
    for grok_alias in ["grok", "grok-cli", "grok-build", "xai", "XAI"] {
        assert_eq!(
            ClientVendor::parse(grok_alias).unwrap(),
            ClientVendor::Known(Harness::Grok)
        );
    }
    assert!(serde_json::from_str::<ClientVendor>("\"   \"").is_err());
}

#[test]
fn register_mode_defaults_to_listen_and_formats_kebab_case() {
    assert_eq!(RegisterMode::default(), RegisterMode::Listen);
    assert_eq!(RegisterMode::Listen.as_str(), "listen");
    assert_eq!(RegisterMode::OnDemand.as_str(), "on-demand");
    assert_eq!(RegisterMode::SendOnly.as_str(), "send-only");
}

#[test]
fn domain_validation_and_registration_authorization_helpers_enforce_invariants() {
    assert_eq!(
        Workspace::parse("  /repo/app  ").unwrap().as_str(),
        "/repo/app"
    );
    assert_eq!(Workspace::parse("   "), Err(DomainError::EmptyWorkspace));

    assert_eq!(
        MessageBody::parse("  indented line\n").unwrap().as_str(),
        "  indented line\n"
    );
    assert_eq!(
        MessageBody::parse(" \n\t "),
        Err(DomainError::EmptyMessageBody)
    );

    assert_eq!(
        normalize_optional_text(Some("  topic  ")).as_deref(),
        Some("topic")
    );
    assert_eq!(normalize_optional_text(Some("   ")), None);
    assert_eq!(normalize_optional_text(None), None);

    let stored = SessionSecret::parse("secret-1").unwrap();
    let wrong = SessionSecret::parse("secret-2").unwrap();
    assert!(authorize_registration(true, &stored, None));
    assert!(authorize_registration(true, &stored, Some(&wrong)));
    assert!(authorize_registration(false, &stored, Some(&stored)));
    assert!(!authorize_registration(false, &stored, Some(&wrong)));
    assert!(!authorize_registration(false, &stored, None));

    assert!(!is_session_reclaimable(
        false,
        TimestampMs::new(1_000).unwrap(),
        None,
        TimestampMs::new(61_000).unwrap(),
        60,
    ));
    assert!(is_session_reclaimable(
        false,
        TimestampMs::new(1_000).unwrap(),
        None,
        TimestampMs::new(61_001).unwrap(),
        60,
    ));
    assert!(!is_session_reclaimable(
        true,
        TimestampMs::new(1_000).unwrap(),
        None,
        TimestampMs::new(10_000_000).unwrap(),
        60,
    ));
    assert!(is_session_reclaimable(
        false,
        TimestampMs::new(1_000).unwrap(),
        Some(TimestampMs::new(1_500).unwrap()),
        TimestampMs::new(2_000).unwrap(),
        3_600,
    ));
    assert!(!is_session_reclaimable(
        true,
        TimestampMs::new(1_000).unwrap(),
        Some(TimestampMs::new(1_500).unwrap()),
        TimestampMs::new(2_000).unwrap(),
        3_600,
    ));
}

#[test]
fn workspace_parse_rejects_nix_store_paths_and_allows_normal_paths() {
    let rejected = [
        ("/nix/store", "/nix/store"),
        ("/nix/store/", "/nix/store/"),
        (
            "/nix/store/0rbrzkk8lk9cggzbv9vprqz2c5gxip4a-claude-skill-demo-0.1.0/share/claude-skills",
            "/nix/store/0rbrzkk8lk9cggzbv9vprqz2c5gxip4a-claude-skill-demo-0.1.0/share/claude-skills",
        ),
        (
            "  /nix/store/0rbrzkk8lk9cggzbv9vprqz2c5gxip4a-claude-skill-demo-0.1.0/share/claude-skills \t\n",
            "/nix/store/0rbrzkk8lk9cggzbv9vprqz2c5gxip4a-claude-skill-demo-0.1.0/share/claude-skills",
        ),
        ("  /nix/store  ", "/nix/store"),
    ];

    for (raw, expected) in rejected {
        let err = Workspace::parse(raw).unwrap_err();
        assert_eq!(
            err,
            DomainError::NixStoreWorkspace {
                workspace: expected.to_owned(),
            }
        );
        let msg = err.to_string();
        assert!(
            msg.contains("repository checkout root directory")
                && msg.contains("/nix/store")
                && msg.contains(expected),
            "unexpected error message for {raw:?}: {msg}"
        );
    }

    let allowed = [
        ("/repo/app", "/repo/app"),
        ("  /repo/nix-skills  ", "/repo/nix-skills"),
        ("/nix/storefront", "/nix/storefront"),
        ("/tmp/nix/store", "/tmp/nix/store"),
        ("agentelegraph", "agentelegraph"),
    ];

    for (raw, expected) in allowed {
        assert_eq!(Workspace::parse(raw).unwrap().as_str(), expected);
    }
}

#[test]
fn idempotency_key_parse_trims_and_enforces_length_and_control_char_bounds() {
    let parsed = IdempotencyKey::parse("  send-123:abc  ").unwrap();
    assert_eq!(parsed.as_str(), "send-123:abc");
    assert_eq!(parsed.to_string(), "send-123:abc");

    // Exact 128 UTF-8 byte boundary succeeds (including multi-byte UTF-8 characters).
    let exact_ascii = "k".repeat(IdempotencyKey::MAX_LEN);
    assert_eq!(
        IdempotencyKey::parse(&exact_ascii).unwrap().as_str(),
        exact_ascii
    );
    let exact_utf8 = "é".repeat(IdempotencyKey::MAX_LEN / 2);
    assert_eq!(exact_utf8.len(), IdempotencyKey::MAX_LEN);
    assert_eq!(
        IdempotencyKey::parse(&exact_utf8).unwrap().as_str(),
        exact_utf8
    );

    // Empty / whitespace-only, > 128 UTF-8 bytes, and control chars fail.
    for bad in [
        "",
        "   \t\n ",
        &"k".repeat(IdempotencyKey::MAX_LEN + 1),
        &format!("{exact_utf8}a"),
        "bad\nkey",
        "bad\x00key",
        "bad\tkey",
    ] {
        assert!(
            matches!(
                IdempotencyKey::parse(bad),
                Err(DomainError::InvalidIdempotencyKey { .. })
            ),
            "expected InvalidIdempotencyKey for {bad:?}"
        );
    }
}

#[test]
fn message_record_wire_json_preserves_exact_schema_and_rejects_impossible_states() {
    let base = |status: DeliveryStatus| MessageRecord {
        id: MessageId::new(42).unwrap(),
        from_session: SessionId::parse("sender").unwrap(),
        to_session: SessionId::parse("receiver").unwrap(),
        thread_id: Some("topic".to_owned()),
        idempotency_key: None,
        body: "hello".to_owned(),
        metadata: BTreeMap::from([("k".to_owned(), "v".to_owned())]),
        status,
        created_at: TimestampMs::new(1_000).unwrap(),
        ack_state: AckState::Unacked,
        ack_updated_at_ms: None,
        ack_note: None,
        require_ack: false,
        ack_timeout_seconds: None,
        ack_deadline_at_ms: None,
        delivery_attempts: 0,
        ack_expired: false,
        unread_alert_at: None,
        unread_alert_sent_at: None,
        ack_expiry_alert_sent_at: None,
        unread_surfaced_at: None,
        unread_resolved_notified_at: None,
        origin_node: None,
        origin_message_id: None,
        envelope_id: None,
    };

    // Pending omits revoked_at, idempotency_key, ack_updated_at_ms, ack_note, unread_alert_at, unread_alert_sent_at (when None) and serializes delivered_at as null.
    let pending = base(DeliveryStatus::Pending);
    let pending_val = serde_json::to_value(&pending).unwrap();
    assert_eq!(pending_val["state"], "pending");
    assert_eq!(pending_val["ack_state"], "unacked");
    assert!(pending_val.get("delivered_at").unwrap().is_null());
    assert!(pending_val.get("revoked_at").is_none());
    assert!(pending_val.get("idempotency_key").is_none());
    assert!(pending_val.get("ack_updated_at_ms").is_none());
    assert!(pending_val.get("ack_note").is_none());
    assert!(pending_val.get("unread_alert_at").is_none());
    assert!(pending_val.get("unread_alert_sent_at").is_none());
    assert!(pending_val.get("unread_surfaced_at").is_none());
    assert!(pending_val.get("unread_resolved_notified_at").is_none());
    assert_eq!(
        serde_json::from_value::<MessageRecord>(pending_val).unwrap(),
        pending
    );

    // Populated unread_alert_at, unread_alert_sent_at, unread_surfaced_at, and
    // unread_resolved_notified_at round-trip cleanly.
    let with_alert = MessageRecord {
        unread_alert_at: Some(TimestampMs::new(301_000).unwrap()),
        unread_alert_sent_at: Some(TimestampMs::new(302_000).unwrap()),
        unread_surfaced_at: Some(TimestampMs::new(302_000).unwrap()),
        unread_resolved_notified_at: Some(TimestampMs::new(310_000).unwrap()),
        ..base(DeliveryStatus::Pending)
    };
    let alert_val = serde_json::to_value(&with_alert).unwrap();
    assert_eq!(alert_val["unread_alert_at"], 301_000);
    assert_eq!(alert_val["unread_alert_sent_at"], 302_000);
    assert_eq!(alert_val["unread_surfaced_at"], 302_000);
    assert_eq!(alert_val["unread_resolved_notified_at"], 310_000);
    assert_eq!(
        serde_json::from_value::<MessageRecord>(alert_val).unwrap(),
        with_alert
    );

    // Acked message serializes ack_state, ack_updated_at_ms, and ack_note cleanly.
    let acked = MessageRecord {
        ack_state: AckState::Failed,
        ack_updated_at_ms: Some(TimestampMs::new(1_800).unwrap()),
        ack_note: Some("missing tool".to_owned()),
        ..base(DeliveryStatus::Delivered {
            at: TimestampMs::new(1_500).unwrap(),
        })
    };
    let acked_val = serde_json::to_value(&acked).unwrap();
    assert_eq!(acked_val["ack_state"], "failed");
    assert_eq!(acked_val["ack_updated_at_ms"], 1_800);
    assert_eq!(acked_val["ack_note"], "missing tool");
    assert_eq!(
        serde_json::from_value::<MessageRecord>(acked_val).unwrap(),
        acked
    );

    // Keyed message serializes idempotency_key and round-trips cleanly.
    let keyed = MessageRecord {
        idempotency_key: Some(IdempotencyKey::parse("req-abc").unwrap()),
        ..base(DeliveryStatus::Pending)
    };
    let keyed_val = serde_json::to_value(&keyed).unwrap();
    assert_eq!(keyed_val["idempotency_key"], "req-abc");
    assert_eq!(
        serde_json::from_value::<MessageRecord>(keyed_val).unwrap(),
        keyed
    );

    // Delivered sets delivered_at and omits revoked_at.
    let delivered = base(DeliveryStatus::Delivered {
        at: TimestampMs::new(1_500).unwrap(),
    });
    let delivered_val = serde_json::to_value(&delivered).unwrap();
    assert_eq!(delivered_val["state"], "delivered");
    assert_eq!(delivered_val["delivered_at"], 1_500);
    assert!(delivered_val.get("revoked_at").is_none());
    assert_eq!(
        serde_json::from_value::<MessageRecord>(delivered_val).unwrap(),
        delivered
    );

    // Revoked sets revoked_at and keeps delivered_at null.
    let revoked = base(DeliveryStatus::Revoked {
        at: TimestampMs::new(1_600).unwrap(),
    });
    let revoked_val = serde_json::to_value(&revoked).unwrap();
    assert_eq!(revoked_val["state"], "revoked");
    assert!(revoked_val.get("delivered_at").unwrap().is_null());
    assert_eq!(revoked_val["revoked_at"], 1_600);
    assert_eq!(
        serde_json::from_value::<MessageRecord>(revoked_val).unwrap(),
        revoked
    );

    // Impossible combinations fail deserialization.
    let impossible_cases = [
        serde_json::json!({
            "id": 42, "from_session": "s", "to_session": "r", "thread_id": null,
            "body": "hi", "metadata": {}, "state": "pending",
            "created_at": 1000, "delivered_at": 1500
        }),
        serde_json::json!({
            "id": 42, "from_session": "s", "to_session": "r", "thread_id": null,
            "body": "hi", "metadata": {}, "state": "delivered",
            "created_at": 1000, "delivered_at": null
        }),
        serde_json::json!({
            "id": 42, "from_session": "s", "to_session": "r", "thread_id": null,
            "body": "hi", "metadata": {}, "state": "delivered",
            "created_at": 1000, "delivered_at": 1500, "revoked_at": 1600
        }),
        serde_json::json!({
            "id": 42, "from_session": "s", "to_session": "r", "thread_id": null,
            "body": "hi", "metadata": {}, "state": "revoked",
            "created_at": 1000, "delivered_at": null
        }),
        serde_json::json!({
            "id": 42, "from_session": "s", "to_session": "r", "thread_id": null,
            "body": "hi", "metadata": {}, "state": "revoked",
            "created_at": 1000, "delivered_at": 1500, "revoked_at": 1600
        }),
        serde_json::json!({
            "id": 42, "from_session": "s", "to_session": "r", "thread_id": null,
            "body": "hi", "metadata": {}, "state": "delivered",
            "created_at": 1000, "delivered_at": 1500,
            "ack_state": "unacked", "ack_updated_at_ms": 1600
        }),
        serde_json::json!({
            "id": 42, "from_session": "s", "to_session": "r", "thread_id": null,
            "body": "hi", "metadata": {}, "state": "delivered",
            "created_at": 1000, "delivered_at": 1500,
            "ack_state": "accepted"
        }),
    ];
    for bad in impossible_cases {
        assert!(
            serde_json::from_value::<MessageRecord>(bad.clone()).is_err(),
            "expected invalid MessageRecord JSON to fail: {bad}"
        );
    }
}

#[test]
fn ack_state_transition_matrix_enforces_all_valid_and_invalid_transitions() {
    let msg_id = MessageId::new(77).unwrap();
    let all_states = [
        AckState::Unacked,
        AckState::Accepted,
        AckState::Started,
        AckState::Finished,
        AckState::Failed,
    ];
    let all_statuses = [
        AckStatus::Accepted,
        AckStatus::Started,
        AckStatus::Finished,
        AckStatus::Failed,
    ];

    for delivery_state in [
        DeliveryState::Pending,
        DeliveryState::Delivered,
        DeliveryState::Revoked,
    ] {
        for current in all_states {
            for requested in all_statuses {
                let expected_ok = delivery_state != DeliveryState::Revoked
                    && matches!(
                        (current, requested),
                        (
                            AckState::Unacked,
                            AckStatus::Accepted
                                | AckStatus::Started
                                | AckStatus::Finished
                                | AckStatus::Failed
                        ) | (
                            AckState::Accepted,
                            AckStatus::Accepted
                                | AckStatus::Started
                                | AckStatus::Finished
                                | AckStatus::Failed
                        ) | (
                            AckState::Started,
                            AckStatus::Started | AckStatus::Finished | AckStatus::Failed
                        )
                    );
                let res = validate_ack_transition(delivery_state, current, requested, msg_id);
                if expected_ok {
                    assert_eq!(
                        res,
                        Ok(requested.into_ack_state()),
                        "expected ({delivery_state:?}, {current:?} -> {requested:?}) to succeed"
                    );
                } else {
                    assert_eq!(
                        res,
                        Err(DomainError::InvalidAckTransition {
                            message_id: msg_id,
                            delivery_state,
                            current,
                            requested,
                        }),
                        "expected ({delivery_state:?}, {current:?} -> {requested:?}) to fail"
                    );
                }
            }
        }
    }

    assert!(!AckState::Unacked.is_terminal());
    assert!(!AckState::Accepted.is_terminal());
    assert!(!AckState::Started.is_terminal());
    assert!(AckState::Finished.is_terminal());
    assert!(AckState::Failed.is_terminal());

    assert!(AckState::Unacked.is_requeueable_on_timeout());
    assert!(AckState::Accepted.is_requeueable_on_timeout());
    assert!(!AckState::Started.is_requeueable_on_timeout());
    assert!(!AckState::Finished.is_requeueable_on_timeout());
    assert!(!AckState::Failed.is_requeueable_on_timeout());

    // Round-trip parsing of AckState and AckStatus strings.
    for state in all_states {
        assert_eq!(AckState::parse(state.as_str()), Ok(state));
    }
    assert!(matches!(
        AckState::parse("bogus"),
        Err(DomainError::InvalidAckState { .. })
    ));
    for status in all_statuses {
        assert_eq!(AckStatus::parse(status.as_str()), Ok(status));
    }
    assert!(matches!(
        AckStatus::parse("unacked"),
        Err(DomainError::InvalidAckStatus { .. })
    ));
}

#[test]
fn validate_ack_note_trims_and_enforces_500_utf8_byte_limit() {
    assert_eq!(validate_ack_note(None), Ok(None));
    assert_eq!(validate_ack_note(Some("")), Ok(None));
    assert_eq!(validate_ack_note(Some("   \t\n ")), Ok(None));
    assert_eq!(
        validate_ack_note(Some("  running tests  "))
            .unwrap()
            .as_deref(),
        Some("running tests")
    );

    // Exact 500 UTF-8 byte boundary passes (ASCII and multi-byte UTF-8).
    let exact_ascii = "n".repeat(MAX_ACK_NOTE_BYTES);
    assert_eq!(
        validate_ack_note(Some(&exact_ascii)).unwrap().as_deref(),
        Some(exact_ascii.as_str())
    );
    let exact_utf8 = "é".repeat(MAX_ACK_NOTE_BYTES / 2);
    assert_eq!(exact_utf8.len(), MAX_ACK_NOTE_BYTES);
    assert_eq!(
        validate_ack_note(Some(&exact_utf8)).unwrap().as_deref(),
        Some(exact_utf8.as_str())
    );

    // 501 UTF-8 bytes fails cleanly with InvalidAckNote.
    let over_ascii = "n".repeat(MAX_ACK_NOTE_BYTES + 1);
    assert!(matches!(
        validate_ack_note(Some(&over_ascii)),
        Err(DomainError::InvalidAckNote { .. })
    ));
    let over_utf8 = format!("{exact_utf8}a");
    assert!(matches!(
        validate_ack_note(Some(&over_utf8)),
        Err(DomainError::InvalidAckNote { .. })
    ));
}

#[test]
fn node_id_parse_enforces_dns_label_and_reserved_invariants() {
    let exact_63 = "a".repeat(NodeId::MAX_LEN);
    let exact_63_with_hyphens = format!("a{}z", "-".repeat(NodeId::MAX_LEN - 2));
    for valid in [
        "a",
        "z",
        "0",
        "9",
        "a0",
        "laptop-1",
        "relay-us-east-01",
        "a--b",
        exact_63.as_str(),
        exact_63_with_hyphens.as_str(),
    ] {
        let parsed = NodeId::parse(valid).unwrap();
        assert_eq!(parsed.as_str(), valid);
        assert_eq!(parsed.as_ref(), valid);
        assert_eq!(parsed.to_string(), valid);
        assert_eq!(valid.parse::<NodeId>().unwrap(), parsed);
        assert_eq!(NodeId::try_from(valid.to_owned()).unwrap(), parsed);
        assert_eq!(parsed.clone().into_inner(), valid);
        assert_eq!(String::from(parsed.clone()), valid);

        let encoded = serde_json::to_string(&parsed).unwrap();
        assert_eq!(encoded, format!("\"{valid}\""));
        let decoded: NodeId = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, parsed);
    }

    let broker_err = NodeId::parse("_broker").unwrap_err();
    assert!(matches!(broker_err, DomainError::InvalidNodeId { .. }));
    assert!(broker_err.to_string().contains("_broker"));
    assert!(broker_err.to_string().contains("reserved"));

    let too_long = "a".repeat(NodeId::MAX_LEN + 1);
    for invalid in [
        "",
        " ",
        " laptop-1",
        "laptop-1 ",
        "laptop 1",
        "laptop\t1",
        "laptop\n1",
        "laptop\r1",
        "laptop\x001",
        "\x1flaptop",
        "laptop\x7f",
        "-",
        "-lead",
        "trail-",
        "-both-",
        "UPPER",
        "Laptop-1",
        "aB",
        "_broker",
        "a_b",
        "a@b",
        "a*b",
        "a?b",
        "a.b",
        "a/b",
        "a:b",
        "café",
        too_long.as_str(),
    ] {
        let err = NodeId::parse(invalid).unwrap_err();
        assert!(
            matches!(err, DomainError::InvalidNodeId { .. }),
            "expected InvalidNodeId for {invalid:?}, got {err:?}"
        );
        assert!(err.to_string().starts_with("invalid node_id: "));
        assert!(invalid.parse::<NodeId>().is_err());
        let encoded = serde_json::to_string(invalid).unwrap();
        assert!(
            serde_json::from_str::<NodeId>(&encoded).is_err(),
            "expected serde rejection for {invalid:?}"
        );
    }
}

#[test]
fn peer_address_parse_display_normalization_and_serde_roundtrip() {
    // Bare local addresses.
    let local = PeerAddress::parse("hank").unwrap();
    assert_eq!(local, PeerAddress::Local(SessionId::parse("hank").unwrap()));
    assert_eq!(local.session().as_str(), "hank");
    assert_eq!(local.node(), None);
    assert!(local.is_local());
    assert!(!local.is_remote());
    assert_eq!(local.to_string(), "hank");
    assert_eq!("hank".parse::<PeerAddress>().unwrap(), local);
    assert_eq!(PeerAddress::try_from("  hank  ".to_owned()).unwrap(), local);
    let local_json = serde_json::to_string(&local).unwrap();
    assert_eq!(local_json, "\"hank\"");
    assert_eq!(
        serde_json::from_str::<PeerAddress>(&local_json).unwrap(),
        local
    );

    // Host-qualified remote addresses.
    let remote = PeerAddress::parse("hank@laptop-1").unwrap();
    assert_eq!(
        remote,
        PeerAddress::Remote {
            session: SessionId::parse("hank").unwrap(),
            node: NodeId::parse("laptop-1").unwrap(),
        }
    );
    assert_eq!(remote.session().as_str(), "hank");
    assert_eq!(remote.node().map(NodeId::as_str), Some("laptop-1"));
    assert!(!remote.is_local());
    assert!(remote.is_remote());
    assert_eq!(remote.to_string(), "hank@laptop-1");
    assert_eq!("  hank@laptop-1  ".parse::<PeerAddress>().unwrap(), remote);
    let remote_json = serde_json::to_string(&remote).unwrap();
    assert_eq!(remote_json, "\"hank@laptop-1\"");
    assert_eq!(
        serde_json::from_str::<PeerAddress>(&remote_json).unwrap(),
        remote
    );

    // Internal spaces inside a session ID remain valid before '@'.
    let spaced_session = PeerAddress::parse("team member@relay-01").unwrap();
    assert_eq!(spaced_session.session().as_str(), "team member");
    assert_eq!(spaced_session.node().map(NodeId::as_str), Some("relay-01"));
    assert_eq!(spaced_session.to_string(), "team member@relay-01");

    // Local-node normalization collapses session@<local_node> to Local(session) only.
    let laptop1 = NodeId::parse("laptop-1").unwrap();
    let laptop2 = NodeId::parse("laptop-2").unwrap();
    assert_eq!(
        remote.clone().normalize_for_local_node(Some(&laptop1)),
        local
    );
    assert_eq!(
        remote.clone().normalize_for_local_node(Some(&laptop2)),
        remote
    );
    assert_eq!(remote.clone().normalize_for_local_node(None), remote);
    assert_eq!(
        local.clone().normalize_for_local_node(Some(&laptop1)),
        local
    );

    // Single-host SessionId behavior remains unchanged (legacy '@' still allowed in SessionId).
    assert_eq!(
        SessionId::parse("legacy@host").unwrap().as_str(),
        "legacy@host"
    );

    // Malformed peer-address syntax errors return InvalidPeerAddress.
    for bad_syntax in [
        "",
        "   ",
        " \t\n ",
        "@",
        "@@",
        "@node",
        "  @node",
        "session@",
        "session@  ",
        "a@b@c",
        "a@@b",
        "@b@",
        "session @node",
        "hank\n",
        "\nhank",
        "hank@laptop-1\n",
        "hank\x00@laptop-1",
        "hank@laptop-1\x00",
        "hank\t@laptop-1",
    ] {
        let err = PeerAddress::parse(bad_syntax).unwrap_err();
        assert!(
            matches!(err, DomainError::InvalidPeerAddress { .. }),
            "expected InvalidPeerAddress for {bad_syntax:?}, got {err:?}"
        );
        assert!(err.to_string().starts_with("invalid peer address: "));
        let encoded = serde_json::to_string(bad_syntax).unwrap();
        assert!(serde_json::from_str::<PeerAddress>(&encoded).is_err());
    }

    // Invalid node parts after '@' return InvalidNodeId.
    let over_node = format!("session@{}", "a".repeat(NodeId::MAX_LEN + 1));
    for bad_node in [
        "session@UPPER",
        "session@_broker",
        "session@-lead",
        "session@trail-",
        "session@ node",
        "session@bad node",
        "session@a*b",
        "session@a?b",
        "session@a.b",
        over_node.as_str(),
    ] {
        let err = PeerAddress::parse(bad_node).unwrap_err();
        assert!(
            matches!(err, DomainError::InvalidNodeId { .. }),
            "expected InvalidNodeId for {bad_node:?}, got {err:?}"
        );
        let encoded = serde_json::to_string(bad_node).unwrap();
        assert!(serde_json::from_str::<PeerAddress>(&encoded).is_err());
    }

    // Oversized session parts return InvalidSessionId.
    let over_local = "s".repeat(SessionId::MAX_LEN + 1);
    let over_remote = format!("{}@laptop-1", "s".repeat(SessionId::MAX_LEN + 1));
    for bad_session in [over_local.as_str(), over_remote.as_str()] {
        let err = PeerAddress::parse(bad_session).unwrap_err();
        assert!(
            matches!(err, DomainError::InvalidSessionId { .. }),
            "expected InvalidSessionId for {bad_session:?}, got {err:?}"
        );
    }
}

#[test]
fn envelope_id_parse_deterministic_v7_ordering_and_serde_roundtrip() {
    let t0 = TimestampMs::new(0).unwrap();
    let t1 = TimestampMs::new(1_700_000_000_000).unwrap();
    let t2 = TimestampMs::new(1_700_000_000_001).unwrap();
    let t_max = TimestampMs::new(EnvelopeId::MAX_TIMESTAMP_MS).unwrap();
    let t_over = TimestampMs::new(EnvelopeId::MAX_TIMESTAMP_MS + 1).unwrap();

    // Deterministic construction from (TimestampMs, random_bytes).
    let rand_bytes = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x11, 0x22];
    let det_a = EnvelopeId::from_timestamp_and_random(t1, rand_bytes).unwrap();
    let det_b = EnvelopeId::from_timestamp_and_random(t1, rand_bytes).unwrap();
    assert_eq!(det_a, det_b);
    assert_eq!(det_a.as_str(), det_b.as_str());
    assert!(det_a.is_v7());
    assert_eq!(det_a.timestamp_ms(), Some(t1));
    assert_eq!(det_a.as_str().len(), 36);
    assert_eq!(&det_a.as_str()[14..15], "7");
    assert!(matches!(&det_a.as_str()[19..20], "8" | "9" | "a" | "b"));
    assert_eq!(format!("{det_a:?}"), format!("EnvelopeId(\"{det_a}\")"));

    // Exact 48-bit timestamp boundaries succeed and preserve embedded millisecond timestamp.
    for boundary in [t0, t1, t_max] {
        let id = EnvelopeId::from_timestamp_and_counter(boundary, 0).unwrap();
        assert!(id.is_v7());
        assert_eq!(id.timestamp_ms(), Some(boundary));
        assert_eq!(EnvelopeId::parse(id.as_str()).unwrap(), id);
        let encoded = serde_json::to_string(&id).unwrap();
        assert_eq!(encoded, format!("\"{}\"", id.as_str()));
        assert_eq!(serde_json::from_str::<EnvelopeId>(&encoded).unwrap(), id);
    }

    // Deterministic counter ordering at identical timestamp, including 62-bit carry boundary.
    let counters = [0_u64, 1, (1_u64 << 62) - 1, 1_u64 << 62, u64::MAX];
    let ordered: Vec<EnvelopeId> = counters
        .iter()
        .map(|&c| EnvelopeId::from_timestamp_and_counter(t1, c).unwrap())
        .collect();
    for pair in ordered.windows(2) {
        assert!(
            pair[0] < pair[1],
            "{} should sort before {}",
            pair[0],
            pair[1]
        );
        assert!(
            pair[0].as_str() < pair[1].as_str(),
            "{} string should sort before {}",
            pair[0].as_str(),
            pair[1].as_str()
        );
    }
    let next_ms_zero = EnvelopeId::from_timestamp_and_counter(t2, 0).unwrap();
    assert!(ordered.last().unwrap() < &next_ms_zero);
    assert!(ordered.last().unwrap().as_str() < next_ms_zero.as_str());

    // Live generation from explicit TimestampMs (no wall clock read).
    let gen_early = EnvelopeId::generate_at(t1).unwrap();
    let gen_late = EnvelopeId::generate_at(t2).unwrap();
    assert!(gen_early.is_v7());
    assert!(gen_late.is_v7());
    assert_eq!(gen_early.timestamp_ms(), Some(t1));
    assert_eq!(gen_late.timestamp_ms(), Some(t2));
    assert!(gen_early < gen_late);
    assert!(gen_early.as_str() < gen_late.as_str());

    // Timestamps beyond 48-bit UUIDv7 range fail with InvalidEnvelopeId.
    for over in [t_over, TimestampMs::new(i64::MAX).unwrap()] {
        assert!(matches!(
            EnvelopeId::generate_at(over),
            Err(DomainError::InvalidEnvelopeId { .. })
        ));
        assert!(matches!(
            EnvelopeId::from_timestamp_and_random(over, rand_bytes),
            Err(DomainError::InvalidEnvelopeId { .. })
        ));
        assert!(matches!(
            EnvelopeId::from_timestamp_and_counter(over, 0),
            Err(DomainError::InvalidEnvelopeId { .. })
        ));
    }

    // Uppercase canonical UUID parses and normalizes to lowercase.
    let upper = det_a.as_str().to_ascii_uppercase();
    let parsed_upper = EnvelopeId::parse(&upper).unwrap();
    assert_eq!(parsed_upper, det_a);
    assert_eq!(parsed_upper.as_str(), det_a.as_str());
    assert_eq!(upper.parse::<EnvelopeId>().unwrap(), det_a);
    assert_eq!(EnvelopeId::try_from(upper).unwrap(), det_a);
    assert_eq!(String::from(det_a.clone()), det_a.as_str());
    assert_eq!(det_a.clone().into_inner(), det_a.as_str());
    assert_eq!(det_a.as_ref(), det_a.as_str());
    assert_eq!(det_a.as_bytes().len(), 16);

    // Non-v7 valid RFC 9562 UUID (e.g. v4) parses cleanly and reports non-v7.
    let v4_raw = "550e8400-e29b-41d4-a716-446655440000";
    let v4 = EnvelopeId::parse(v4_raw).unwrap();
    assert_eq!(v4.as_str(), v4_raw);
    assert!(!v4.is_v7());
    assert_eq!(v4.timestamp_ms(), None);

    // Nil UUID and malformed strings fail with InvalidEnvelopeId.
    for invalid in [
        "",
        "   ",
        "not-a-uuid",
        "00000000-0000-0000-0000-000000000000",
        "018f22e279b070008000000000000001",
        "{018f22e2-79b0-7000-8000-000000000001}",
        "urn:uuid:018f22e2-79b0-7000-8000-000000000001",
        " 018f22e2-79b0-7000-8000-000000000001 ",
        "018f22e2-79b0-7000-8000-00000000000g",
        "018f22e2-79b0-7000-8000-000000000001\n",
        "018f22e2-79b0-7000-8000-00000000000",
    ] {
        let err = EnvelopeId::parse(invalid).unwrap_err();
        assert!(
            matches!(err, DomainError::InvalidEnvelopeId { .. }),
            "expected InvalidEnvelopeId for {invalid:?}, got {err:?}"
        );
        assert!(err.to_string().starts_with("invalid envelope_id: "));
        let encoded = serde_json::to_string(invalid).unwrap();
        assert!(
            serde_json::from_str::<EnvelopeId>(&encoded).is_err(),
            "expected serde rejection for {invalid:?}"
        );
    }
}

mod prop_tests {
    use proptest::prelude::*;

    use super::*;

    #[derive(Debug, Clone)]
    enum DeliveryOp {
        Deliver(i64),
        Revoke(i64),
    }

    #[derive(Debug, Clone)]
    enum SecretChoice {
        None,
        Matching,
        Wrong,
    }

    #[derive(Debug, Clone)]
    struct RegisterOp {
        delta_ms: u32,
        caller_already_bound: bool,
        secret_choice: SecretChoice,
        has_active_listener: bool,
        ttl_seconds: u64,
        seed_legacy_without_secret: bool,
    }

    fn delivery_op_strategy() -> impl Strategy<Value = DeliveryOp> {
        prop_oneof![
            (0_i64..10_000_000).prop_map(DeliveryOp::Deliver),
            (0_i64..10_000_000).prop_map(DeliveryOp::Revoke),
        ]
    }

    fn register_op_strategy() -> impl Strategy<Value = RegisterOp> {
        (
            0_u32..120_000,
            any::<bool>(),
            prop_oneof![
                Just(SecretChoice::None),
                Just(SecretChoice::Matching),
                Just(SecretChoice::Wrong),
            ],
            any::<bool>(),
            1_u64..120,
            any::<bool>(),
        )
            .prop_map(
                |(
                    delta_ms,
                    caller_already_bound,
                    secret_choice,
                    has_active_listener,
                    ttl_seconds,
                    seed_legacy_without_secret,
                )| RegisterOp {
                    delta_ms,
                    caller_already_bound,
                    secret_choice,
                    has_active_listener,
                    ttl_seconds,
                    seed_legacy_without_secret,
                },
            )
    }

    proptest! {
        #[test]
        fn delivery_status_sequence_oracle_forbids_terminal_transitions(
            ops in prop::collection::vec(delivery_op_strategy(), 1..40)
        ) {
            let mut status = DeliveryStatus::Pending;
            let mut terminal_at: Option<(DeliveryState, TimestampMs)> = None;

            for op in ops {
                match op {
                    DeliveryOp::Deliver(raw_ts) => {
                        let at = TimestampMs::new(raw_ts).unwrap();
                        let result = status.deliver(at);
                        match terminal_at {
                            None => {
                                let next = result.expect("deliver from Pending must succeed");
                                prop_assert_eq!(next, DeliveryStatus::Delivered { at });
                                status = next;
                                terminal_at = Some((DeliveryState::Delivered, at));
                            }
                            Some((expected_state, expected_at)) => {
                                prop_assert_eq!(result, Err(expected_state));
                                match expected_state {
                                    DeliveryState::Delivered => {
                                        prop_assert_eq!(status, DeliveryStatus::Delivered { at: expected_at });
                                    }
                                    DeliveryState::Revoked => {
                                        prop_assert_eq!(status, DeliveryStatus::Revoked { at: expected_at });
                                    }
                                    DeliveryState::QueuedForPeer | DeliveryState::Pending => {
                                        unreachable!()
                                    }
                                }
                            }
                        }
                    }
                    DeliveryOp::Revoke(raw_ts) => {
                        let at = TimestampMs::new(raw_ts).unwrap();
                        let result = status.revoke(at);
                        match terminal_at {
                            None => {
                                let next = result.expect("revoke from Pending must succeed");
                                prop_assert_eq!(next, DeliveryStatus::Revoked { at });
                                status = next;
                                terminal_at = Some((DeliveryState::Revoked, at));
                            }
                            Some((expected_state, expected_at)) => {
                                prop_assert_eq!(result, Err(expected_state));
                                match expected_state {
                                    DeliveryState::Delivered => {
                                        prop_assert_eq!(status, DeliveryStatus::Delivered { at: expected_at });
                                    }
                                    DeliveryState::Revoked => {
                                        prop_assert_eq!(status, DeliveryStatus::Revoked { at: expected_at });
                                    }
                                    DeliveryState::QueuedForPeer | DeliveryState::Pending => {
                                        unreachable!()
                                    }
                                }
                            }
                        }
                    }
                }

                // Lossless column projection and reconstruction invariant.
                let (state, delivered_at, revoked_at) = status.to_parts();
                prop_assert_eq!(
                    DeliveryStatus::from_parts(state, delivered_at, revoked_at).unwrap(),
                    status
                );
                // Mutual exclusion: delivered_at and revoked_at can never both be Some.
                prop_assert!(!(delivered_at.is_some() && revoked_at.is_some()));
            }
        }

        #[test]
        fn registration_decision_sequence_oracle_never_reclaims_live_session(
            ops in prop::collection::vec(register_op_strategy(), 1..30)
        ) {
            let mut clock_ms: i64 = 1_000;
            let mut slot: Option<(TimestampMs, TimestampMs, Option<SessionSecret>)> = None;

            for (step, op) in ops.into_iter().enumerate() {
                clock_ms = clock_ms.saturating_add(i64::from(op.delta_ms));
                let now = TimestampMs::new(clock_ms).unwrap();
                let generated_secret = SessionSecret::parse(&format!("gen-{step}")).unwrap();

                if op.seed_legacy_without_secret
                    && let Some((_, _, ref mut sec)) = slot
                {
                    *sec = None;
                }

                let provided_secret = match (&slot, &op.secret_choice) {
                    (_, SecretChoice::None) => None,
                    (Some((_, _, Some(stored))), SecretChoice::Matching) => Some(stored.clone()),
                    (_, SecretChoice::Matching | SecretChoice::Wrong) => {
                        Some(SessionSecret::parse(&format!("wrong-{step}")).unwrap())
                    }
                };

                let input = RegisterInput {
                    session_id: SessionId::parse("peer-slot").unwrap(),
                    vendor: ClientVendor::Known(Harness::Antigravity),
                    workspace: "/repo/app".to_owned(),
                    description: None,
                    conversation_id: None,
                    metadata: BTreeMap::new(),
                    supports_claude_channel: false,
                    mode: RegisterMode::Listen,
                    caller_already_bound: op.caller_already_bound,
                    provided_secret,
                    generated_secret: generated_secret.clone(),
                    has_active_listener: op.has_active_listener,
                    session_ttl_seconds: op.ttl_seconds,
                    static_identity: None,
                    now,
                };

                let existing = match slot.as_ref() {
                    None => ExistingSession::Absent,
                    Some((registered_at, last_seen_at, secret)) => ExistingSession::Present {
                        registered_at: *registered_at,
                        last_seen_at: *last_seen_at,
                        exited_at: None,
                        secret: secret.as_ref(),
                        session_epoch: 1,
                    },
                };

                let decision = decide_registration(existing, &input);
                let resolution = resolve_registration(existing, &input);

                match slot.clone() {
                    None => {
                        prop_assert_eq!(decision, Ok(RegistrationDecision::CreateNew));
                        let res = resolution.unwrap();
                        prop_assert!(res.created);
                        prop_assert_eq!(res.registered_at, now);
                        prop_assert_eq!(&res.session_secret, &generated_secret);
                        slot = Some((res.registered_at, now, Some(res.session_secret)));
                    }
                    Some((orig_reg, last_seen, Some(stored))) => {
                        let authorized = op.caller_already_bound
                            || input
                                .provided_secret
                                .as_ref()
                                .is_some_and(|p| stored.constant_time_eq(p));
                        let reclaimable = is_session_reclaimable(
                            op.has_active_listener,
                            last_seen,
                            None,
                            now,
                            op.ttl_seconds,
                        );

                        if authorized {
                            prop_assert_eq!(
                                decision,
                                Ok(RegistrationDecision::RefreshExisting {
                                    registered_at: orig_reg,
                                    secret: stored.clone(),
                                })
                            );
                            let res = resolution.unwrap();
                            prop_assert!(!res.created);
                            prop_assert_eq!(res.registered_at, orig_reg);
                            prop_assert_eq!(&res.session_secret, &stored);
                            slot = Some((res.registered_at, now, Some(res.session_secret)));
                        } else if reclaimable {
                            prop_assert!(!op.has_active_listener);
                            prop_assert_eq!(decision, Ok(RegistrationDecision::ReclaimExpired));
                            let res = resolution.unwrap();
                            prop_assert!(res.created);
                            prop_assert_eq!(res.registered_at, now);
                            prop_assert_eq!(&res.session_secret, &generated_secret);
                            slot = Some((res.registered_at, now, Some(res.session_secret)));
                        } else {
                            // Live session with unauthorized caller must NEVER be reclaimed.
                            let expected_err = DomainError::UnauthorizedSession {
                                session_id: input.session_id.clone(),
                            };
                            prop_assert_eq!(decision, Err(expected_err.clone()));
                            prop_assert_eq!(resolution, Err(expected_err));
                        }
                    }
                    Some((orig_reg, last_seen, None)) => {
                        let reclaimable = is_session_reclaimable(
                            op.has_active_listener,
                            last_seen,
                            None,
                            now,
                            op.ttl_seconds,
                        );
                        if reclaimable {
                            prop_assert_eq!(decision, Ok(RegistrationDecision::ReclaimExpired));
                            let res = resolution.unwrap();
                            prop_assert!(res.created);
                            prop_assert_eq!(res.registered_at, now);
                            prop_assert_eq!(&res.session_secret, &generated_secret);
                            slot = Some((res.registered_at, now, Some(res.session_secret)));
                        } else {
                            prop_assert_eq!(
                                decision,
                                Ok(RegistrationDecision::RefreshExisting {
                                    registered_at: orig_reg,
                                    secret: generated_secret.clone(),
                                })
                            );
                            let res = resolution.unwrap();
                            prop_assert!(!res.created);
                            prop_assert_eq!(res.registered_at, orig_reg);
                            prop_assert_eq!(&res.session_secret, &generated_secret);
                            slot = Some((res.registered_at, now, Some(res.session_secret)));
                        }
                    }
                }
            }
        }
    }

    fn valid_node_id_string_strategy() -> impl Strategy<Value = String> {
        let alnum = prop::sample::select(
            "abcdefghijklmnopqrstuvwxyz0123456789"
                .chars()
                .collect::<Vec<_>>(),
        );
        let body = prop::sample::select(
            "abcdefghijklmnopqrstuvwxyz0123456789-"
                .chars()
                .collect::<Vec<_>>(),
        );
        prop_oneof![
            alnum.clone().prop_map(|c| c.to_string()),
            (
                alnum.clone(),
                prop::collection::vec(body, 0..=(NodeId::MAX_LEN - 2)),
                alnum,
            )
                .prop_map(|(first, mid, last)| {
                    let mut out = String::with_capacity(mid.len() + 2);
                    out.push(first);
                    out.extend(mid);
                    out.push(last);
                    out
                }),
        ]
    }

    fn is_valid_node_id_oracle(raw: &str) -> bool {
        let bytes = raw.as_bytes();
        let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        (1..=NodeId::MAX_LEN).contains(&bytes.len())
            && raw != BROKER_SYSTEM_SESSION_ID
            && bytes.first().copied().is_some_and(is_alnum)
            && bytes.last().copied().is_some_and(is_alnum)
            && bytes.iter().copied().all(|b| is_alnum(b) || b == b'-')
    }

    fn valid_at_free_session_string_strategy() -> impl Strategy<Value = String> {
        let edge_char = prop::sample::select(
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_.:/"
                .chars()
                .collect::<Vec<_>>(),
        );
        let mid_char = prop::sample::select(
            "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_.:/ "
                .chars()
                .collect::<Vec<_>>(),
        );
        prop_oneof![
            edge_char.clone().prop_map(|c| c.to_string()),
            (
                edge_char.clone(),
                prop::collection::vec(mid_char, 0..=(SessionId::MAX_LEN - 2)),
                edge_char,
            )
                .prop_map(|(first, mid, last)| {
                    let mut out = String::with_capacity(mid.len() + 2);
                    out.push(first);
                    out.extend(mid);
                    out.push(last);
                    out
                }),
        ]
    }

    fn valid_peer_address_strategy() -> impl Strategy<Value = PeerAddress> {
        prop_oneof![
            valid_at_free_session_string_strategy()
                .prop_map(|s| PeerAddress::Local(SessionId::parse(&s).unwrap())),
            (
                valid_at_free_session_string_strategy(),
                valid_node_id_string_strategy(),
            )
                .prop_map(|(s, n)| PeerAddress::Remote {
                    session: SessionId::parse(&s).unwrap(),
                    node: NodeId::parse(&n).unwrap(),
                }),
        ]
    }

    proptest! {
        #[test]
        fn node_id_valid_inputs_roundtrip_parse_display_and_serde(
            raw in valid_node_id_string_strategy()
        ) {
            let parsed = NodeId::parse(&raw).unwrap();
            prop_assert_eq!(parsed.as_str(), raw.as_str());
            prop_assert_eq!(parsed.to_string(), raw);
            prop_assert_eq!(parsed.as_str().parse::<NodeId>().unwrap(), parsed.clone());
            let encoded = serde_json::to_string(&parsed).unwrap();
            let decoded: NodeId = serde_json::from_str(&encoded).unwrap();
            prop_assert_eq!(decoded, parsed);
        }

        #[test]
        fn node_id_parse_matches_dns_label_oracle_on_arbitrary_inputs(
            raw in prop_oneof![
                valid_node_id_string_strategy(),
                Just(String::new()),
                Just("_broker".to_owned()),
                "[A-Za-z0-9@*?_.\\- \t\n]{0,70}",
                any::<String>(),
            ]
        ) {
            let expected_ok = is_valid_node_id_oracle(&raw);
            let result = NodeId::parse(&raw);
            prop_assert_eq!(result.is_ok(), expected_ok);
            if let Ok(id) = result {
                prop_assert_eq!(id.as_str(), raw.as_str());
            }
        }

        #[test]
        fn peer_address_roundtrips_display_parse_serde_and_local_node_normalization(
            addr in valid_peer_address_strategy(),
            local_node_raw in valid_node_id_string_strategy(),
        ) {
            let formatted = addr.to_string();
            let reparsed = PeerAddress::parse(&formatted).unwrap();
            prop_assert_eq!(reparsed.clone(), addr.clone());
            prop_assert_eq!(formatted.parse::<PeerAddress>().unwrap(), addr.clone());

            let encoded = serde_json::to_string(&addr).unwrap();
            let decoded: PeerAddress = serde_json::from_str(&encoded).unwrap();
            prop_assert_eq!(decoded, addr.clone());

            let local_node = NodeId::parse(&local_node_raw).unwrap();
            let normalized = addr.clone().normalize_for_local_node(Some(&local_node));
            // Normalization is idempotent and collapses only matching local_node remotes.
            prop_assert_eq!(
                normalized.clone().normalize_for_local_node(Some(&local_node)),
                normalized.clone()
            );
            match &addr {
                PeerAddress::Local(session) => {
                    prop_assert_eq!(&normalized, &PeerAddress::Local(session.clone()));
                }
                PeerAddress::Remote { session, node } if node == &local_node => {
                    prop_assert_eq!(&normalized, &PeerAddress::Local(session.clone()));
                }
                PeerAddress::Remote { .. } => {
                    prop_assert_eq!(&normalized, &addr);
                }
            }
        }

        #[test]
        fn peer_address_rejects_multi_at_and_empty_component_inputs(
            session in valid_at_free_session_string_strategy(),
            node in valid_node_id_string_strategy(),
            extra in valid_node_id_string_strategy(),
        ) {
            let multi_at = format!("{session}@{node}@{extra}");
            let empty_session = format!("@{node}");
            let empty_node = format!("{session}@");
            let space_before_at = format!("{session} @{node}");

            for malformed in [multi_at, empty_session, empty_node, space_before_at] {
                prop_assert!(
                    matches!(
                        PeerAddress::parse(&malformed),
                        Err(DomainError::InvalidPeerAddress { .. })
                    ),
                    "expected InvalidPeerAddress for {malformed:?}"
                );
            }
        }

        #[test]
        fn envelope_id_v7_preserves_timestamp_monotonic_order_and_roundtrips(
            t1_raw in 0_i64..=EnvelopeId::MAX_TIMESTAMP_MS,
            t2_raw in 0_i64..=EnvelopeId::MAX_TIMESTAMP_MS,
            c1 in any::<u64>(),
            c2 in any::<u64>(),
            rand1 in any::<[u8; 10]>(),
            rand2 in any::<[u8; 10]>(),
        ) {
            let t1 = TimestampMs::new(t1_raw).unwrap();
            let t2 = TimestampMs::new(t2_raw).unwrap();

            let id1 = EnvelopeId::from_timestamp_and_counter(t1, c1).unwrap();
            let id2 = EnvelopeId::from_timestamp_and_counter(t2, c2).unwrap();

            prop_assert!(id1.is_v7());
            prop_assert_eq!(id1.timestamp_ms(), Some(t1));
            prop_assert_eq!(EnvelopeId::from_timestamp_and_counter(t1, c1).unwrap(), id1.clone());

            // Strict lexicographical ordering matches (timestamp, counter) tuple order.
            let expected_ord = (t1_raw, c1).cmp(&(t2_raw, c2));
            prop_assert_eq!(id1.cmp(&id2), expected_ord);
            prop_assert_eq!(id1.as_str().cmp(id2.as_str()), expected_ord);

            // Parse, uppercase canonicalization, Display, FromStr, and serde round-trips.
            let canonical = id1.to_string();
            prop_assert_eq!(EnvelopeId::parse(&canonical).unwrap(), id1.clone());
            prop_assert_eq!(
                EnvelopeId::parse(&canonical.to_ascii_uppercase()).unwrap(),
                id1.clone()
            );
            prop_assert_eq!(canonical.parse::<EnvelopeId>().unwrap(), id1.clone());
            let encoded = serde_json::to_string(&id1).unwrap();
            let decoded: EnvelopeId = serde_json::from_str(&encoded).unwrap();
            prop_assert_eq!(decoded, id1);

            // Deterministic random-bytes constructor preserves timestamp and cross-ms ordering.
            let r1 = EnvelopeId::from_timestamp_and_random(t1, rand1).unwrap();
            let r2 = EnvelopeId::from_timestamp_and_random(t2, rand2).unwrap();
            prop_assert!(r1.is_v7());
            prop_assert_eq!(r1.timestamp_ms(), Some(t1));
            prop_assert_eq!(EnvelopeId::from_timestamp_and_random(t1, rand1).unwrap(), r1.clone());
            prop_assert_eq!(EnvelopeId::parse(r1.as_str()).unwrap(), r1.clone());
            if t1_raw < t2_raw {
                prop_assert!(r1 < r2);
                prop_assert!(r1.as_str() < r2.as_str());
            } else if t1_raw > t2_raw {
                prop_assert!(r1 > r2);
                prop_assert!(r1.as_str() > r2.as_str());
            }
        }
    }

    #[test]
    fn decide_registration_enforces_static_identity_secret_and_takeover_rules() {
        let configured_secret = SessionSecret::parse("configured-hank-secret").unwrap();
        let wrong_secret = SessionSecret::parse("wrong-secret").unwrap();
        let generated_secret = SessionSecret::parse("generated-ignored").unwrap();
        let session_id = SessionId::parse("hank").unwrap();
        let make_input = |provided_secret: Option<SessionSecret>,
                          caller_already_bound: bool,
                          has_active_listener: bool,
                          allow_takeover: bool,
                          now_ms: i64| RegisterInput {
            session_id: session_id.clone(),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo/codex".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            caller_already_bound,
            provided_secret,
            generated_secret: generated_secret.clone(),
            has_active_listener,
            session_ttl_seconds: 60,
            static_identity: Some(StaticIdentityPolicy {
                secret: configured_secret.clone(),
                allow_takeover,
                dormant_seed: false,
            }),
            now: TimestampMs::new(now_ms).unwrap(),
        };

        let unauth = Err(DomainError::UnauthorizedSession {
            session_id: session_id.clone(),
        });

        // 1. First registration without secret or with wrong secret fails.
        assert_eq!(
            decide_registration(
                ExistingSession::Absent,
                &make_input(None, false, false, true, 1_000),
            ),
            unauth
        );
        assert_eq!(
            decide_registration(
                ExistingSession::Absent,
                &make_input(Some(wrong_secret.clone()), false, false, true, 1_000),
            ),
            unauth
        );

        // 2. First registration with matching secret creates with configured secret (ignoring generated).
        let created_input = make_input(Some(configured_secret.clone()), false, false, true, 1_000);
        assert_eq!(
            decide_registration(ExistingSession::Absent, &created_input),
            Ok(RegistrationDecision::CreateNew)
        );
        let created_res = resolve_registration(ExistingSession::Absent, &created_input).unwrap();
        assert!(created_res.created);
        assert!(!created_res.superseded_existing);
        assert_eq!(created_res.registered_at, TimestampMs::new(1_000).unwrap());
        assert_eq!(created_res.session_secret, configured_secret);

        let present_live = ExistingSession::Present {
            registered_at: TimestampMs::new(1_000).unwrap(),
            last_seen_at: TimestampMs::new(5_000).unwrap(),
            exited_at: None,
            secret: Some(&configured_secret),
            session_epoch: 1,
        };

        // 3. Active session with matching secret and allow_takeover=true produces TakeoverExisting.
        let takeover_input = make_input(Some(configured_secret.clone()), false, true, true, 6_000);
        assert_eq!(
            decide_registration(present_live, &takeover_input),
            Ok(RegistrationDecision::TakeoverExisting {
                registered_at: TimestampMs::new(1_000).unwrap(),
                secret: configured_secret.clone(),
            })
        );
        let takeover_res = resolve_registration(present_live, &takeover_input).unwrap();
        assert!(!takeover_res.created);
        assert!(takeover_res.superseded_existing);
        assert_eq!(takeover_res.session_secret, configured_secret);

        // 4. Active session with allow_takeover=false rejects unbound challenger, allows bound refresh.
        assert_eq!(
            decide_registration(
                present_live,
                &make_input(Some(configured_secret.clone()), false, false, false, 6_000),
            ),
            unauth
        );
        assert_eq!(
            decide_registration(
                present_live,
                &make_input(Some(configured_secret.clone()), true, true, false, 6_000),
            ),
            Ok(RegistrationDecision::RefreshExisting {
                registered_at: TimestampMs::new(1_000).unwrap(),
                secret: configured_secret.clone(),
            })
        );

        // 5. Missing or wrong secret STILL fails after TTL expiry or clean exit (never reclaimable).
        let present_exited = ExistingSession::Present {
            registered_at: TimestampMs::new(1_000).unwrap(),
            last_seen_at: TimestampMs::new(5_000).unwrap(),
            exited_at: Some(TimestampMs::new(5_500).unwrap()),
            secret: Some(&configured_secret),
            session_epoch: 1,
        };
        assert_eq!(
            decide_registration(
                present_live,
                &make_input(None, false, false, true, 1_000_000),
            ),
            unauth
        );
        assert_eq!(
            decide_registration(present_exited, &make_input(None, false, false, true, 6_000),),
            unauth
        );
        assert_eq!(
            decide_registration(
                present_exited,
                &make_input(Some(wrong_secret), false, false, true, 6_000),
            ),
            unauth
        );

        // 6. After TTL expiry or clean exit with matching secret, even allow_takeover=false
        //    reclaims ownership, increments session_epoch, and marks superseded_existing=true.
        let expired_res = resolve_registration(
            present_live,
            &make_input(Some(configured_secret.clone()), false, false, false, 70_000),
        )
        .unwrap();
        assert!(!expired_res.created);
        assert!(expired_res.superseded_existing);
        assert_eq!(expired_res.session_epoch, 2);
        assert_eq!(expired_res.session_secret, configured_secret);

        let exited_res = resolve_registration(
            present_exited,
            &make_input(Some(configured_secret.clone()), false, false, false, 6_000),
        )
        .unwrap();
        assert!(!exited_res.created);
        assert!(exited_res.superseded_existing);
        assert_eq!(exited_res.session_epoch, 2);
        assert_eq!(exited_res.session_secret, configured_secret);
    }

    #[test]
    fn delivery_status_requeue_expired_and_ack_lease_helpers() {
        let t = |ms: i64| TimestampMs::new(ms).unwrap();

        // DeliveryStatus::requeue_expired only transitions Delivered -> Pending.
        assert_eq!(
            DeliveryStatus::Delivered { at: t(1_000) }.requeue_expired(),
            Ok(DeliveryStatus::Pending)
        );
        assert_eq!(
            DeliveryStatus::Pending.requeue_expired(),
            Err(DeliveryState::Pending)
        );
        assert_eq!(
            DeliveryStatus::Revoked { at: t(1_000) }.requeue_expired(),
            Err(DeliveryState::Revoked)
        );

        // resolve_ack_lease validates combinations cleanly.
        assert_eq!(resolve_ack_lease(false, None, 60), Ok((false, None)));
        assert_eq!(resolve_ack_lease(true, None, 60), Ok((true, Some(60))));
        assert_eq!(resolve_ack_lease(true, Some(15), 60), Ok((true, Some(15))));
        assert!(matches!(
            resolve_ack_lease(true, Some(0), 60),
            Err(DomainError::InvalidAckTimeout { .. })
        ));
        assert!(matches!(
            resolve_ack_lease(false, Some(15), 60),
            Err(DomainError::InvalidAckTimeout { .. })
        ));
        assert!(matches!(
            resolve_ack_lease(true, Some(u64::MAX), 60),
            Err(DomainError::InvalidAckTimeout { .. })
        ));

        // MessageRecord deliver -> is_ack_expired -> requeue_expired preserves delivery_attempts.
        let pending = MessageRecord {
            id: MessageId::new(1).unwrap(),
            from_session: SessionId::parse("hank").unwrap(),
            to_session: SessionId::parse("agnes").unwrap(),
            thread_id: None,
            idempotency_key: None,
            body: "check lease".to_owned(),
            metadata: BTreeMap::new(),
            status: DeliveryStatus::Pending,
            created_at: t(1_000),
            ack_state: AckState::Unacked,
            ack_updated_at_ms: None,
            ack_note: None,
            require_ack: true,
            ack_timeout_seconds: Some(30),
            ack_deadline_at_ms: None,
            delivery_attempts: 0,
            ack_expired: false,
            unread_alert_at: None,
            unread_alert_sent_at: None,
            ack_expiry_alert_sent_at: None,
            unread_surfaced_at: None,
            unread_resolved_notified_at: None,
            origin_node: None,
            origin_message_id: None,
            envelope_id: None,
        };
        assert!(!pending.is_ack_expired(t(999_999)));

        let delivered = pending.clone().deliver(t(2_000)).unwrap();
        assert_eq!(delivered.delivery_attempts, 1);
        assert_eq!(delivered.ack_deadline_at_ms, Some(t(32_000)));
        assert!(!delivered.is_ack_expired(t(31_999)));
        assert!(delivered.is_ack_expired(t(32_000)));
        assert!(delivered.clone().with_ack_expired(t(32_000)).ack_expired);
        assert!(!delivered.clone().with_ack_expired(t(31_999)).ack_expired);

        // Non-terminal accepted and started leases expire once past their (renewed) deadline;
        // pending, revoked, and terminal finished/failed states clear the deadline and never expire.
        let policy = RedeliveryPolicy::enabled(3);
        let accepted = MessageRecord {
            ack_state: AckState::Accepted,
            ack_updated_at_ms: Some(t(5_000)),
            ack_note: Some("queued".to_owned()),
            ack_deadline_at_ms: next_ack_deadline_on_ack(
                DeliveryState::Delivered,
                true,
                Some(30),
                AckState::Accepted,
                t(5_000),
            ),
            ..delivered.clone()
        };
        assert_eq!(accepted.ack_deadline_at_ms, Some(t(35_000)));
        assert!(!accepted.is_ack_expired(t(34_999)));
        assert!(accepted.is_ack_expired(t(35_000)));
        assert!(policy.should_requeue(&accepted, t(35_000)));

        // Non-delivered states never receive a deadline or report ack_expired.
        assert_eq!(
            next_ack_deadline_on_ack(
                DeliveryState::Pending,
                true,
                Some(30),
                AckState::Started,
                t(5_000)
            ),
            None
        );
        assert_eq!(
            next_ack_deadline_on_ack(
                DeliveryState::Revoked,
                true,
                Some(30),
                AckState::Started,
                t(5_000)
            ),
            None
        );
        assert!(!is_ack_lease_expired(
            DeliveryState::Pending,
            true,
            AckState::Started,
            Some(t(1_000)),
            t(99_000)
        ));
        assert!(!is_ack_lease_expired(
            DeliveryState::Revoked,
            true,
            AckState::Started,
            Some(t(1_000)),
            t(99_000)
        ));

        // Delivering a pre-acked terminal message never stamps a non-NULL ack_deadline_at_ms.
        let pre_finished = MessageRecord {
            ack_state: AckState::Finished,
            ack_updated_at_ms: Some(t(1_500)),
            ..pending.clone()
        };
        let delivered_pre_finished = pre_finished.deliver(t(2_000)).unwrap();
        assert_eq!(delivered_pre_finished.ack_deadline_at_ms, None);
        assert!(!delivered_pre_finished.is_ack_expired(t(99_000)));

        // Re-queueing an expired accepted message resets ack state/note/timestamp cleanly.
        let requeued_accepted = accepted.requeue_expired().unwrap();
        assert_eq!(requeued_accepted.status, DeliveryStatus::Pending);
        assert_eq!(requeued_accepted.ack_state, AckState::Unacked);
        assert_eq!(requeued_accepted.ack_updated_at_ms, None);
        assert_eq!(requeued_accepted.ack_note, None);
        assert_eq!(requeued_accepted.ack_deadline_at_ms, None);
        assert_eq!(requeued_accepted.delivery_attempts, 1);

        let started = MessageRecord {
            ack_state: AckState::Started,
            ack_updated_at_ms: Some(t(10_000)),
            ack_deadline_at_ms: next_ack_deadline_on_ack(
                DeliveryState::Delivered,
                true,
                Some(30),
                AckState::Started,
                t(10_000),
            ),
            ..delivered.clone()
        };
        assert_eq!(started.ack_deadline_at_ms, Some(t(40_000)));
        assert!(!started.is_ack_expired(t(39_999)));
        assert!(started.is_ack_expired(t(40_000)));
        // Safe redelivery invariant: never auto-requeue after started.
        assert!(!policy.should_requeue(&started, t(40_000)));

        for terminal_state in [AckState::Finished, AckState::Failed] {
            let terminal_deadline = next_ack_deadline_on_ack(
                DeliveryState::Delivered,
                true,
                Some(30),
                terminal_state,
                t(12_000),
            );
            assert_eq!(terminal_deadline, None);
            let terminal = MessageRecord {
                ack_state: terminal_state,
                ack_updated_at_ms: Some(t(12_000)),
                ack_deadline_at_ms: terminal_deadline,
                ..delivered.clone()
            };
            assert!(!terminal.is_ack_expired(t(99_000)));
            assert!(!policy.should_requeue(&terminal, t(99_000)));
        }

        // AckTimeoutAlertMeta round-trips through metadata cleanly (both local and remote/None).
        let ack_meta = AckTimeoutAlertMeta {
            original_message_id: MessageId::new(42).unwrap(),
            original_to_session: SessionId::parse("agnes").unwrap(),
            ack_state: AckState::Started,
            recipient_status: Some(RecipientStatus::Stale),
            waited_seconds: 90,
        };
        let encoded = ack_meta.to_metadata();
        assert!(is_ack_timeout_alert_metadata(&encoded));
        assert!(is_broker_alert_metadata(&encoded));
        assert!(!is_unread_timeout_alert_metadata(&encoded));
        assert_eq!(AckTimeoutAlertMeta::from_metadata(&encoded), Some(ack_meta));

        let remote_ack_meta = AckTimeoutAlertMeta {
            original_message_id: MessageId::new(43).unwrap(),
            original_to_session: SessionId::parse("agnes@laptop-2").unwrap(),
            ack_state: AckState::Started,
            recipient_status: None,
            waited_seconds: 120,
        };
        let remote_encoded = remote_ack_meta.to_metadata();
        assert!(!remote_encoded.contains_key(ALERT_META_RECIPIENT_STATUS_KEY));
        assert_eq!(
            AckTimeoutAlertMeta::from_metadata(&remote_encoded),
            Some(remote_ack_meta)
        );

        // Re-queueing clears delivered_at and ack_deadline_at_ms while keeping delivery_attempts = 1.
        let requeued = delivered.requeue_expired().unwrap();
        assert_eq!(requeued.status, DeliveryStatus::Pending);
        assert_eq!(requeued.ack_deadline_at_ms, None);
        assert_eq!(requeued.delivery_attempts, 1);
        assert!(!requeued.is_ack_expired(t(99_000)));

        let second_delivery = requeued.deliver(t(35_000)).unwrap();
        assert_eq!(second_delivery.delivery_attempts, 2);
        assert_eq!(second_delivery.ack_deadline_at_ms, Some(t(65_000)));
    }

    #[test]
    fn conversation_id_validation_normalizes_and_enforces_bounds() {
        assert_eq!(validate_conversation_id(None), Ok(None));
        assert_eq!(validate_conversation_id(Some("")), Ok(None));
        assert_eq!(validate_conversation_id(Some("   \t\n  ")), Ok(None));
        assert_eq!(
            validate_conversation_id(Some("  conv-abc-123  ")),
            Ok(Some("conv-abc-123".to_owned()))
        );

        // Exact 256 UTF-8 byte boundary succeeds (ASCII and multi-byte UTF-8).
        let exact_ascii = "c".repeat(MAX_CONVERSATION_ID_BYTES);
        assert_eq!(
            validate_conversation_id(Some(&exact_ascii)),
            Ok(Some(exact_ascii.clone()))
        );
        let exact_utf8 = "é".repeat(MAX_CONVERSATION_ID_BYTES / 2);
        assert_eq!(exact_utf8.len(), MAX_CONVERSATION_ID_BYTES);
        assert_eq!(
            validate_conversation_id(Some(&exact_utf8)),
            Ok(Some(exact_utf8.clone()))
        );

        // Exceeding 256 UTF-8 bytes or containing control characters fails.
        for bad in [
            "c".repeat(MAX_CONVERSATION_ID_BYTES + 1),
            format!("{exact_utf8}a"),
            "conv\nid".to_owned(),
            "conv\rid".to_owned(),
            "conv\tid".to_owned(),
            "conv\x00id".to_owned(),
            "\x1fconv".to_owned(),
            "conv\x7fid".to_owned(),
        ] {
            let err = validate_conversation_id(Some(&bad)).unwrap_err();
            assert!(
                matches!(err, DomainError::InvalidConversationId { .. }),
                "expected InvalidConversationId for {bad:?}, got {err:?}"
            );
            assert!(err.to_string().starts_with("invalid conversation_id: "));
        }
    }

    #[test]
    fn session_metadata_validation_enforces_entry_key_and_value_bounds() {
        assert_eq!(
            validate_session_metadata(&BTreeMap::new()),
            Ok(BTreeMap::new())
        );

        // Exact 16 entries, 64-byte key, 512-byte value, and empty value succeed.
        let exact_entries: BTreeMap<String, String> = (0..MAX_SESSION_METADATA_ENTRIES)
            .map(|i| (format!("key-{i:02}"), format!("val-{i}")))
            .collect();
        assert_eq!(
            validate_session_metadata(&exact_entries),
            Ok(exact_entries.clone())
        );

        let exact_bounds = BTreeMap::from([
            (
                "k".repeat(MAX_SESSION_METADATA_KEY_BYTES),
                "v".repeat(MAX_SESSION_METADATA_VALUE_BYTES),
            ),
            (
                "é".repeat(MAX_SESSION_METADATA_KEY_BYTES / 2),
                "é".repeat(MAX_SESSION_METADATA_VALUE_BYTES / 2),
            ),
            ("empty_val".to_owned(), String::new()),
        ]);
        assert_eq!(validate_session_metadata(&exact_bounds), Ok(exact_bounds));

        // > 16 entries fails.
        let mut too_many = exact_entries;
        too_many.insert("key-16".to_owned(), "overflow".to_owned());
        assert!(matches!(
            validate_session_metadata(&too_many),
            Err(DomainError::InvalidSessionMetadata { .. })
        ));

        // Blank, whitespace-padded, control-char, or oversized keys and oversized values fail.
        let invalid_cases = [
            BTreeMap::from([(String::new(), "v".to_owned())]),
            BTreeMap::from([("   ".to_owned(), "v".to_owned())]),
            BTreeMap::from([(" leading".to_owned(), "v".to_owned())]),
            BTreeMap::from([("trailing ".to_owned(), "v".to_owned())]),
            BTreeMap::from([("bad\nkey".to_owned(), "v".to_owned())]),
            BTreeMap::from([("bad\tkey".to_owned(), "v".to_owned())]),
            BTreeMap::from([("bad\x00key".to_owned(), "v".to_owned())]),
            BTreeMap::from([(
                "k".repeat(MAX_SESSION_METADATA_KEY_BYTES + 1),
                "v".to_owned(),
            )]),
            BTreeMap::from([(
                "k".to_owned(),
                "v".repeat(MAX_SESSION_METADATA_VALUE_BYTES + 1),
            )]),
        ];
        for bad in invalid_cases {
            let err = validate_session_metadata(&bad).unwrap_err();
            assert!(
                matches!(err, DomainError::InvalidSessionMetadata { .. }),
                "expected InvalidSessionMetadata for {bad:?}, got {err:?}"
            );
            assert!(err.to_string().starts_with("invalid session metadata: "));
        }
    }

    #[test]
    fn resolve_session_attributes_handles_create_refresh_merge_and_reclaim_reset() {
        let existing_meta = BTreeMap::from([
            ("transcript_path".to_owned(), "/tmp/a.jsonl".to_owned()),
            ("tmux_pane".to_owned(), "%1".to_owned()),
        ]);

        // Created / reclaimed strictly uses incoming values even when existing state is present.
        assert_eq!(
            resolve_session_attributes(
                true,
                Some("conv-old"),
                Some(&existing_meta),
                None,
                BTreeMap::new(),
            ),
            Ok((None, BTreeMap::new()))
        );
        let fresh_meta = BTreeMap::from([("model".to_owned(), "gpt-5".to_owned())]);
        assert_eq!(
            resolve_session_attributes(
                true,
                Some("conv-old"),
                Some(&existing_meta),
                Some("conv-new".to_owned()),
                fresh_meta.clone(),
            ),
            Ok((Some("conv-new".to_owned()), fresh_meta))
        );

        // Refresh omitting conversation_id and metadata preserves existing values.
        assert_eq!(
            resolve_session_attributes(
                false,
                Some("conv-old"),
                Some(&existing_meta),
                None,
                BTreeMap::new(),
            ),
            Ok((Some("conv-old".to_owned()), existing_meta.clone()))
        );

        // Refresh supplying conversation_id and partial metadata updates + merges cleanly.
        let update_meta = BTreeMap::from([
            ("tmux_pane".to_owned(), "%2".to_owned()),
            ("model".to_owned(), "claude".to_owned()),
        ]);
        assert_eq!(
            resolve_session_attributes(
                false,
                Some("conv-old"),
                Some(&existing_meta),
                Some("conv-updated".to_owned()),
                update_meta,
            ),
            Ok((
                Some("conv-updated".to_owned()),
                BTreeMap::from([
                    ("model".to_owned(), "claude".to_owned()),
                    ("tmux_pane".to_owned(), "%2".to_owned()),
                    ("transcript_path".to_owned(), "/tmp/a.jsonl".to_owned()),
                ]),
            ))
        );

        // Refresh merge exceeding MAX_SESSION_METADATA_ENTRIES fails cleanly.
        let full_existing: BTreeMap<String, String> = (0..MAX_SESSION_METADATA_ENTRIES)
            .map(|i| (format!("k{i:02}"), "v".to_owned()))
            .collect();
        let overflow = resolve_session_attributes(
            false,
            Some("conv-old"),
            Some(&full_existing),
            None,
            BTreeMap::from([("extra".to_owned(), "boom".to_owned())]),
        );
        assert!(matches!(
            overflow,
            Err(DomainError::InvalidSessionMetadata { .. })
        ));
    }

    #[test]
    fn session_record_and_peer_summary_omit_empty_conversation_id_and_metadata_on_wire() {
        let now = TimestampMs::new(1_000).unwrap();
        let empty_record = SessionRecord {
            session_id: SessionId::parse("peer-1").unwrap(),
            vendor: ClientVendor::Known(Harness::Codex),
            workspace: "/repo".to_owned(),
            description: None,
            conversation_id: None,
            metadata: BTreeMap::new(),
            supports_claude_channel: false,
            mode: RegisterMode::Listen,
            registered_at: now,
            last_seen_at: now,
            exited_at: None,
            session_epoch: 1,
        };
        let empty_json = serde_json::to_value(&empty_record).unwrap();
        assert!(empty_json.get("conversation_id").is_none());
        assert!(empty_json.get("metadata").is_none());
        assert_eq!(
            serde_json::from_value::<SessionRecord>(empty_json).unwrap(),
            empty_record
        );

        let populated_peer = PeerSummary {
            session_id: SessionId::parse("peer-2").unwrap(),
            vendor: ClientVendor::Known(Harness::Antigravity),
            workspace: "/repo".to_owned(),
            description: Some("worker".to_owned()),
            conversation_id: Some("conv-42".to_owned()),
            metadata: BTreeMap::from([("tmux_pane".to_owned(), "%9".to_owned())]),
            supports_claude_channel: false,
            mode: RegisterMode::OnDemand,
            registered_at: now,
            last_seen_at: now,
            unread_count: 1,
        };
        let pop_json = serde_json::to_value(&populated_peer).unwrap();
        assert_eq!(pop_json["conversation_id"], "conv-42");
        assert_eq!(pop_json["metadata"]["tmux_pane"], "%9");
        assert_eq!(
            serde_json::from_value::<PeerSummary>(pop_json).unwrap(),
            populated_peer
        );
    }

    #[test]
    fn resolve_unread_alert_deadline_enforces_three_way_semantics_and_saturation() {
        let now = TimestampMs::new(10_000).unwrap();

        // 1. None falls back to configured default (non-zero schedules deadline, 0 disables).
        assert_eq!(
            resolve_unread_alert_deadline(None, 300, now),
            Some(TimestampMs::new(310_000).unwrap())
        );
        assert_eq!(resolve_unread_alert_deadline(None, 0, now), None);

        // 2. Some(0) explicitly disables even when broker default is non-zero.
        assert_eq!(resolve_unread_alert_deadline(Some(0), 300, now), None);
        assert_eq!(resolve_unread_alert_deadline(Some(0), 0, now), None);

        // 3. Some(n) with n > 0 overrides both zero and non-zero broker defaults.
        assert_eq!(
            resolve_unread_alert_deadline(Some(45), 300, now),
            Some(TimestampMs::new(55_000).unwrap())
        );
        assert_eq!(
            resolve_unread_alert_deadline(Some(45), 0, now),
            Some(TimestampMs::new(55_000).unwrap())
        );

        // 4. Extreme durations saturate safely without overflow.
        assert_eq!(
            resolve_unread_alert_deadline(Some(u64::MAX), 300, now),
            Some(TimestampMs::new(i64::MAX).unwrap())
        );
    }

    #[test]
    fn compute_unread_alert_in_seconds_handles_missing_sent_future_subsecond_and_overdue() {
        let t = |ms: i64| TimestampMs::new(ms).unwrap();

        // No deadline -> None.
        assert_eq!(compute_unread_alert_in_seconds(None, None, t(10_000)), None);

        // Already alerted -> None regardless of whether now is before or after deadline.
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(50_000)), Some(t(50_100)), t(60_000)),
            None
        );
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(50_000)), Some(t(40_000)), t(45_000)),
            None
        );

        // Exact remaining seconds and sub-second ceiling (so 0 only surfaces once now >= deadline).
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(148_000)), None, t(10_000)),
            Some(138)
        );
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(11_001)), None, t(10_000)),
            Some(2)
        );
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(11_000)), None, t(10_000)),
            Some(1)
        );
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(10_500)), None, t(10_000)),
            Some(1)
        );
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(10_001)), None, t(10_000)),
            Some(1)
        );

        // Exact deadline and past deadline saturate at Some(0).
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(10_000)), None, t(10_000)),
            Some(0)
        );
        assert_eq!(
            compute_unread_alert_in_seconds(Some(t(10_000)), None, t(99_999)),
            Some(0)
        );
    }

    #[test]
    fn queued_for_peer_delivery_and_outbox_invariants_reject_impossible_states() {
        let t = |ms: i64| TimestampMs::new(ms).unwrap();
        let node = NodeId::parse("laptop-1").unwrap();
        let env_id = EnvelopeId::from_timestamp_and_counter(t(1_000), 1).unwrap();

        assert_eq!(DeliveryState::QueuedForPeer.as_str(), "queued_for_peer");
        assert_eq!(
            DeliveryState::parse("queued_for_peer"),
            Ok(DeliveryState::QueuedForPeer)
        );
        assert_eq!(
            serde_json::to_value(DeliveryState::QueuedForPeer).unwrap(),
            serde_json::json!("queued_for_peer")
        );

        let queued = DeliveryStatus::QueuedForPeer;
        assert!(queued.is_queued_for_peer());
        assert!(!queued.is_pending());
        assert_eq!(queued.delivered_at(), None);
        assert_eq!(queued.revoked_at(), None);
        assert_eq!(queued.confirm_peer_ingest(), Ok(DeliveryStatus::Pending));
        assert_eq!(
            queued.revoke(t(2_000)),
            Ok(DeliveryStatus::Revoked { at: t(2_000) })
        );
        assert_eq!(queued.deliver(t(2_000)), Err(DeliveryState::QueuedForPeer));
        assert_eq!(queued.requeue_expired(), Err(DeliveryState::QueuedForPeer));
        assert_eq!(
            DeliveryStatus::Pending.confirm_peer_ingest(),
            Err(DeliveryState::Pending)
        );
        assert_eq!(
            DeliveryStatus::Delivered { at: t(2_000) }.confirm_peer_ingest(),
            Err(DeliveryState::Delivered)
        );
        assert_eq!(
            DeliveryStatus::Revoked { at: t(2_000) }.confirm_peer_ingest(),
            Err(DeliveryState::Revoked)
        );

        assert_eq!(
            DeliveryStatus::from_parts(DeliveryState::QueuedForPeer, None, None),
            Ok(DeliveryStatus::QueuedForPeer)
        );
        assert!(matches!(
            DeliveryStatus::from_parts(DeliveryState::QueuedForPeer, Some(t(1_000)), None),
            Err(DomainError::InvalidDeliveryState { .. })
        ));
        assert!(matches!(
            DeliveryStatus::from_parts(DeliveryState::QueuedForPeer, None, Some(t(1_000))),
            Err(DomainError::InvalidDeliveryState { .. })
        ));

        let mid = MessageId::new(9).unwrap();
        assert!(matches!(
            validate_ack_transition(
                DeliveryState::QueuedForPeer,
                AckState::Unacked,
                AckStatus::Accepted,
                mid,
            ),
            Err(DomainError::InvalidAckTransition {
                delivery_state: DeliveryState::QueuedForPeer,
                ..
            })
        ));

        let record = MessageRecord {
            id: mid,
            from_session: SessionId::parse("hank").unwrap(),
            to_session: SessionId::parse("agnes@laptop-2").unwrap(),
            thread_id: Some("sync".to_owned()),
            idempotency_key: None,
            body: "queued payload".to_owned(),
            metadata: BTreeMap::new(),
            status: DeliveryStatus::QueuedForPeer,
            created_at: t(1_000),
            ack_state: AckState::Unacked,
            ack_updated_at_ms: None,
            ack_note: None,
            require_ack: true,
            ack_timeout_seconds: Some(30),
            ack_deadline_at_ms: None,
            delivery_attempts: 0,
            ack_expired: false,
            unread_alert_at: None,
            unread_alert_sent_at: None,
            ack_expiry_alert_sent_at: None,
            unread_surfaced_at: None,
            unread_resolved_notified_at: None,
            origin_node: Some(node),
            origin_message_id: Some(MessageId::new(7).unwrap()),
            envelope_id: Some(env_id),
        };
        let encoded = serde_json::to_value(&record).unwrap();
        assert_eq!(encoded["state"], "queued_for_peer");
        assert_eq!(encoded["origin_node"], "laptop-1");
        assert_eq!(encoded["origin_message_id"], 7);
        assert!(encoded["envelope_id"].is_string());
        assert_eq!(
            serde_json::from_value::<MessageRecord>(encoded).unwrap(),
            record
        );

        for impossible in [
            serde_json::json!({
                "id": 9, "from_session": "hank", "to_session": "agnes@laptop-2",
                "thread_id": null, "body": "hi", "metadata": {},
                "state": "queued_for_peer", "created_at": 1000, "delivered_at": null,
                "require_ack": true, "ack_timeout_seconds": 30, "ack_deadline_at_ms": 31000
            }),
            serde_json::json!({
                "id": 9, "from_session": "hank", "to_session": "agnes@laptop-2",
                "thread_id": null, "body": "hi", "metadata": {},
                "state": "queued_for_peer", "created_at": 1000, "delivered_at": null,
                "ack_state": "accepted", "ack_updated_at_ms": 1100
            }),
            serde_json::json!({
                "id": 9, "from_session": "hank", "to_session": "agnes@laptop-2",
                "thread_id": null, "body": "hi", "metadata": {},
                "state": "queued_for_peer", "created_at": 1000, "delivered_at": 1500
            }),
            serde_json::json!({
                "id": 9, "from_session": "hank", "to_session": "agnes@laptop-2",
                "thread_id": null, "body": "hi", "metadata": {},
                "state": "queued_for_peer", "created_at": 1000, "delivered_at": null,
                "revoked_at": 1500
            }),
            serde_json::json!({
                "id": 9, "from_session": "hank", "to_session": "agnes",
                "thread_id": null, "body": "hi", "metadata": {},
                "state": "pending", "created_at": 1000, "delivered_at": null,
                "require_ack": true, "ack_timeout_seconds": 30, "ack_deadline_at_ms": 31000
            }),
        ] {
            assert!(
                serde_json::from_value::<MessageRecord>(impossible.clone()).is_err(),
                "impossible wire record must be rejected: {impossible}"
            );
        }

        assert!(matches!(
            OutboxId::new(0),
            Err(DomainError::InvalidOutboxId { value: 0 })
        ));
        assert!(matches!(
            OutboxId::new(-5),
            Err(DomainError::InvalidOutboxId { value: -5 })
        ));
        let oid = OutboxId::new(1).unwrap();
        for kind in [
            FederationEnvelopeKind::Message,
            FederationEnvelopeKind::DeliveryReceipt,
            FederationEnvelopeKind::Ack,
            FederationEnvelopeKind::Revoke,
        ] {
            assert_eq!(FederationEnvelopeKind::parse(kind.as_str()), Ok(kind));
        }
        assert!(matches!(
            FederationEnvelopeKind::parse("bogus"),
            Err(DomainError::InvalidFederationEnvelopeKind { .. })
        ));

        for state in [
            FederationOutboxState::Pending,
            FederationOutboxState::Relayed,
            FederationOutboxState::Delivered,
            FederationOutboxState::Cancelled,
            FederationOutboxState::DeadLetter,
        ] {
            assert_eq!(FederationOutboxState::parse(state.as_str()), Ok(state));
        }
        assert!(matches!(
            FederationOutboxState::parse("bogus"),
            Err(DomainError::InvalidFederationOutboxState { .. })
        ));
        assert_eq!(
            FederationOutboxState::Pending.validate_transition(oid, FederationOutboxState::Relayed),
            Ok(FederationOutboxState::Relayed)
        );
        assert_eq!(
            FederationOutboxState::Relayed
                .validate_transition(oid, FederationOutboxState::Delivered),
            Ok(FederationOutboxState::Delivered)
        );
        assert!(matches!(
            FederationOutboxState::Relayed.validate_transition(oid, FederationOutboxState::Pending),
            Err(DomainError::InvalidOutboxTransition { .. })
        ));
        for terminal in [
            FederationOutboxState::Delivered,
            FederationOutboxState::Cancelled,
            FederationOutboxState::DeadLetter,
        ] {
            assert!(terminal.is_terminal());
            assert!(matches!(
                terminal.validate_transition(oid, FederationOutboxState::Pending),
                Err(DomainError::InvalidOutboxTransition { .. })
            ));
        }

        assert!(validate_outbox_payload_json(r#"{"kind":"message"}"#).is_ok());
        assert!(matches!(
            validate_outbox_payload_json("   "),
            Err(DomainError::InvalidOutboxPayload { .. })
        ));
        assert!(matches!(
            validate_outbox_payload_json("{not-json"),
            Err(DomainError::InvalidOutboxPayload { .. })
        ));
    }
}
