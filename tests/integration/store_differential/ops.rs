//! Randomized `StoreOp` model and `proptest` strategies for differential `BrokerStore` testing.
//!
//! Designed as a pure, backend-agnostic operation vocabulary so future `BrokerStore` extensions
//! (Plan `12` acks/leases/activity, Plans `04`/`05`/`10` migrations, and Plan `08` external
//! `StorageBackend` plugins) can add new variants and reuse the same generator patterns.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use agentelegraph::core::{
    AckStatus, ClientVendor, Harness, IdempotencyKey, MAX_ACK_NOTE_BYTES, MAX_ACTIVITY_LIMIT,
    MAX_CONVERSATION_ID_BYTES, MAX_HISTORY_LIMIT, MAX_SESSION_METADATA_ENTRIES,
    MAX_SESSION_METADATA_KEY_BYTES, MAX_SESSION_METADATA_VALUE_BYTES, RedeliveryPolicy,
    RegisterMode, SessionId, SessionSecret, StaticIdentityPolicy,
};
use proptest::prelude::*;

/// Static identity session configured with `allow_takeover: true`.
pub const STATIC_TAKEOVER_SESSION: &str = "static-takeover";

/// Static identity session configured with `allow_takeover: false`.
pub const STATIC_LOCKED_SESSION: &str = "static-locked";

/// Unregistered target ID used to exercise `DomainError::UnknownTargetSession`.
pub const UNKNOWN_TARGET_SESSION: &str = "ghost-peer";

/// Bounded pool of sessions exercised by every generated sequence.
pub const ALL_SESSIONS: &[&str] = &[
    "alpha",
    "beta",
    "gamma",
    STATIC_TAKEOVER_SESSION,
    STATIC_LOCKED_SESSION,
];

/// Bounded pool of Streamable HTTP MCP transport session IDs.
pub const MCP_SESSIONS: &[&str] = &["mcp-1", "mcp-2"];

/// Bounded pool of idempotency keys (small to trigger frequent retries and conflicts).
const IDEMPOTENCY_KEYS: &[&str] = &["idem-1", "idem-2", "idem-3"];

/// Meaningful clock increments spanning sub-second ticks and exact TTL boundaries.
const CLOCK_DELTAS_MS: &[i64] = &[
    0, 1, 50, 500, 4_999, 5_000, 5_001, 9_999, 10_000, 10_001, 60_001,
];

/// TTL values (seconds) spanning zero, short, and standard windows.
pub const TTL_BUCKETS_SECS: &[u64] = &[0, 5, 10, 60];

/// History query limits testing zero, small pages, defaults, and clamping above `MAX_HISTORY_LIMIT`.
const HISTORY_LIMITS: &[usize] = &[0, 1, 2, 5, 50, MAX_HISTORY_LIMIT + 15];

/// Activity lookback windows (seconds) spanning zero, short, and long windows.
pub const ACTIVITY_WINDOW_BUCKETS_SECS: &[u64] = &[0, 5, 30, 3_600];

/// Activity query limits testing zero, small pages, defaults, and clamping above `MAX_ACTIVITY_LIMIT`.
const ACTIVITY_LIMITS: &[usize] = &[0, 1, 2, 5, 50, MAX_ACTIVITY_LIMIT + 10];

/// MCP protocol versions cycled across `save_mcp_session` updates.
pub const MCP_INIT_PAYLOADS: &[&str] = &[
    r#"{"protocolVersion":"2025-03-26"}"#,
    r#"{"protocolVersion":"2025-06-18"}"#,
];

/// Resolves the static identity policy (if any) for a session in [`ALL_SESSIONS`].
pub fn static_policy_for(session_name: &str) -> Option<StaticIdentityPolicy> {
    match session_name {
        STATIC_TAKEOVER_SESSION => Some(StaticIdentityPolicy {
            secret: parse_secret("sec-static-takeover"),
            allow_takeover: true,
            dormant_seed: false,
        }),
        STATIC_LOCKED_SESSION => Some(StaticIdentityPolicy {
            secret: parse_secret("sec-static-locked"),
            allow_takeover: false,
            dormant_seed: false,
        }),
        _ => None,
    }
}

/// Parses a static test fixture session ID.
pub fn parse_session_id(raw: &str) -> SessionId {
    SessionId::parse(raw).unwrap()
}

/// Parses a static test fixture session secret.
pub fn parse_secret(raw: &str) -> SessionSecret {
    SessionSecret::parse(raw).unwrap()
}

/// Parses a static test fixture idempotency key.
pub fn parse_idempotency_key(raw: &str) -> IdempotencyKey {
    IdempotencyKey::parse(raw).unwrap()
}

/// How `Register` picks `provided_secret` relative to tracked oracle secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretChoice {
    None,
    CurrentStored,
    PreviousStale,
    StaticConfigured,
    Wrong,
}

/// Dynamic selector for a message ID in `RevokeMessage` or `ListMessages.since_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageTarget {
    Earliest,
    Latest,
    ByIndex(usize),
    Unknown(i64),
}

/// Recipient selector for `SendMessage` (known pool or unregistered ghost session).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipientChoice {
    Pool(usize),
    UnknownGhost,
}

/// Logical operation executed in lockstep against both stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreOp {
    AdvanceClock {
        delta_ms: i64,
    },
    Register {
        session_idx: usize,
        vendor: ClientVendor,
        workspace: String,
        description: Option<String>,
        conversation_id: Option<String>,
        metadata: BTreeMap<String, String>,
        supports_claude_channel: bool,
        mode: RegisterMode,
        caller_already_bound: bool,
        secret_choice: SecretChoice,
        has_active_listener: bool,
        ttl_seconds: u64,
    },
    MarkSessionExited {
        session_idx: usize,
    },
    SendMessage {
        from_idx: usize,
        to: RecipientChoice,
        thread_id: Option<String>,
        idempotency_key: Option<String>,
        body: String,
        metadata: BTreeMap<String, String>,
        require_ack: bool,
        ack_timeout_seconds: Option<u64>,
        unread_alert_after_seconds: Option<u64>,
    },
    DrainUnread {
        session_idx: usize,
        backdate_ms: i64,
        redelivery: RedeliveryPolicy,
        verify_immediate_redrain_empty: bool,
    },
    DrainMatchingReply {
        to_idx: usize,
        from_idx: usize,
        thread_id: Option<String>,
        since_back_ms: i64,
        backdate_ms: i64,
        redelivery: RedeliveryPolicy,
    },
    ListMessages {
        caller_idx: usize,
        peer_idx: Option<usize>,
        thread_id: Option<String>,
        since_target: Option<MessageTarget>,
        limit: usize,
    },
    GetMessage {
        caller_idx: usize,
        target: MessageTarget,
    },
    AckMessage {
        caller_idx: usize,
        target: MessageTarget,
        status: AckStatus,
        note: Option<String>,
    },
    ListSessions {
        ttl_seconds: u64,
    },
    ActivitySnapshot {
        window_seconds: u64,
        waiting_only: bool,
        limit: usize,
        ttl_seconds: u64,
    },
    RevokeMessage {
        caller_idx: usize,
        target: MessageTarget,
    },
    ClaimDueUnreadAlerts {
        limit: usize,
    },
    ClaimDueAckExpiryAlerts {
        limit: usize,
    },
    PruneExpired {
        ttl_seconds: u64,
    },
    SaveMcpSession {
        mcp_idx: usize,
        payload_idx: usize,
        bound_session_idx: Option<usize>,
    },
    BindMcpSession {
        mcp_idx: usize,
        session_idx: usize,
    },
    DeleteMcpSession {
        mcp_idx: usize,
    },
    Restart,
}

fn arb_session_idx() -> impl Strategy<Value = usize> {
    0..ALL_SESSIONS.len()
}

fn arb_mcp_idx() -> impl Strategy<Value = usize> {
    0..MCP_SESSIONS.len()
}

fn arb_vendor() -> impl Strategy<Value = ClientVendor> {
    prop_oneof![
        Just(ClientVendor::Known(Harness::Antigravity)),
        Just(ClientVendor::Known(Harness::ClaudeCode)),
        Just(ClientVendor::Known(Harness::Codex)),
        Just(ClientVendor::Known(Harness::OpenCode)),
        Just(ClientVendor::Other("custom-agent".to_owned())),
    ]
}

fn arb_mode() -> impl Strategy<Value = RegisterMode> {
    prop_oneof![
        Just(RegisterMode::Listen),
        Just(RegisterMode::OnDemand),
        Just(RegisterMode::SendOnly),
    ]
}

fn arb_workspace() -> impl Strategy<Value = String> {
    prop_oneof![
        6 => Just("/repo/a".to_owned()),
        4 => Just("  /repo/b  ".to_owned()),
        4 => Just("/repo/c".to_owned()),
        1 => Just("   ".to_owned()),
        1 => Just("/nix/store/abc123-pkg".to_owned()),
    ]
}

fn arb_description() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        Just(None),
        Just(Some("   ".to_owned())),
        Just(Some("  worker  ".to_owned())),
        Just(Some("primary".to_owned())),
    ]
}

fn arb_secret_choice() -> impl Strategy<Value = SecretChoice> {
    prop_oneof![
        4 => Just(SecretChoice::CurrentStored),
        3 => Just(SecretChoice::StaticConfigured),
        3 => Just(SecretChoice::None),
        2 => Just(SecretChoice::Wrong),
        2 => Just(SecretChoice::PreviousStale),
    ]
}

fn arb_ttl_seconds() -> impl Strategy<Value = u64> {
    prop::sample::select(TTL_BUCKETS_SECS)
}

fn arb_thread_id() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        3 => Just(None),
        2 => Just(Some("   ".to_owned())),
        4 => Just(Some("t1".to_owned())),
        2 => Just(Some("  t1  ".to_owned())),
        3 => Just(Some("t2".to_owned())),
    ]
}

fn arb_idempotency_key() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        4 => Just(None),
        6 => prop::sample::select(IDEMPOTENCY_KEYS).prop_map(|k| Some((*k).to_owned())),
    ]
}

fn arb_body() -> impl Strategy<Value = String> {
    prop_oneof![
        5 => Just("hello".to_owned()),
        4 => Just("  indented body  ".to_owned()),
        4 => Just("reply-ok".to_owned()),
        3 => Just("unicode 🚀 日本語".to_owned()),
        1 => Just("   \n\t ".to_owned()),
    ]
}

fn arb_metadata() -> impl Strategy<Value = BTreeMap<String, String>> {
    let key = prop_oneof![
        Just("priority".to_owned()),
        Just("tag".to_owned()),
        Just("k\"quote".to_owned()),
    ];
    let val = prop_oneof![
        Just("high".to_owned()),
        Just("v\\slash\nline".to_owned()),
        Just("🚀".to_owned()),
        Just(String::new()),
    ];
    prop::collection::btree_map(key, val, 0..=2)
}

fn arb_recipient_choice() -> impl Strategy<Value = RecipientChoice> {
    prop_oneof![
        9 => arb_session_idx().prop_map(RecipientChoice::Pool),
        1 => Just(RecipientChoice::UnknownGhost),
    ]
}

fn arb_message_target() -> impl Strategy<Value = MessageTarget> {
    prop_oneof![
        3 => Just(MessageTarget::Earliest),
        4 => Just(MessageTarget::Latest),
        3 => (0usize..8).prop_map(MessageTarget::ByIndex),
        1 => Just(MessageTarget::Unknown(999_999)),
    ]
}

fn arb_backdate_ms() -> impl Strategy<Value = i64> {
    prop_oneof![
        6 => Just(0_i64),
        2 => Just(500_i64),
        1 => Just(2_500_i64),
    ]
}

fn arb_since_back_ms() -> impl Strategy<Value = i64> {
    prop::sample::select(&[0_i64, 500_i64, 5_000_i64, 100_000_i64][..])
}

fn arb_ack_status() -> impl Strategy<Value = AckStatus> {
    prop_oneof![
        Just(AckStatus::Accepted),
        Just(AckStatus::Started),
        Just(AckStatus::Finished),
        Just(AckStatus::Failed),
    ]
}

fn arb_ack_note() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        4 => Just(None),
        2 => Just(Some("   ".to_owned())),
        4 => Just(Some("  working on it  ".to_owned())),
        3 => Just(Some("build failed: ✅ 日本語".to_owned())),
        1 => Just(Some("n".repeat(MAX_ACK_NOTE_BYTES))),
        1 => Just(Some("n".repeat(MAX_ACK_NOTE_BYTES + 1))),
    ]
}

fn arb_conversation_id() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        4 => Just(None),
        2 => Just(Some("   ".to_owned())),
        4 => Just(Some("  conv-alpha-1  ".to_owned())),
        4 => Just(Some("conv-beta-2".to_owned())),
        1 => Just(Some("c".repeat(MAX_CONVERSATION_ID_BYTES))),
        1 => Just(Some("c".repeat(MAX_CONVERSATION_ID_BYTES + 1))),
        1 => Just(Some("bad\nconv".to_owned())),
    ]
}

fn arb_session_metadata() -> impl Strategy<Value = BTreeMap<String, String>> {
    let valid_key = prop_oneof![
        Just("transcript_path".to_owned()),
        Just("cmux_pane".to_owned()),
        Just("model".to_owned()),
        Just("k_unicode_日本語".to_owned()),
    ];
    let valid_val = prop_oneof![
        Just("/tmp/transcript.jsonl".to_owned()),
        Just("pane-1".to_owned()),
        Just("val\"quote\\slash".to_owned()),
        Just(String::new()),
    ];
    let valid_map = prop::collection::btree_map(valid_key, valid_val, 0..=3);
    let oversized_map = Just(
        (0..=MAX_SESSION_METADATA_ENTRIES)
            .map(|i| (format!("k{i:02}"), "v".to_owned()))
            .collect::<BTreeMap<_, _>>(),
    );
    let bad_key_map = prop_oneof![
        Just(BTreeMap::from([("   ".to_owned(), "v".to_owned())])),
        Just(BTreeMap::from([(" leading ".to_owned(), "v".to_owned())])),
        Just(BTreeMap::from([("bad\nkey".to_owned(), "v".to_owned())])),
        Just(BTreeMap::from([(
            "k".repeat(MAX_SESSION_METADATA_KEY_BYTES + 1),
            "v".to_owned(),
        )])),
        Just(BTreeMap::from([(
            "big".to_owned(),
            "v".repeat(MAX_SESSION_METADATA_VALUE_BYTES + 1),
        )])),
    ];
    prop_oneof![
        10 => valid_map,
        1 => oversized_map,
        1 => bad_key_map,
    ]
}

/// Strategy generating a single [`StoreOp`].
pub fn arb_store_op(include_restart: bool) -> BoxedStrategy<StoreOp> {
    let register = (
        arb_session_idx(),
        arb_vendor(),
        arb_workspace(),
        arb_description(),
        arb_conversation_id(),
        arb_session_metadata(),
        any::<bool>(),
        arb_mode(),
        any::<bool>(),
        arb_secret_choice(),
        any::<bool>(),
        arb_ttl_seconds(),
    )
        .prop_map(
            |(
                session_idx,
                vendor,
                workspace,
                description,
                conversation_id,
                metadata,
                supports_claude_channel,
                mode,
                caller_already_bound,
                secret_choice,
                has_active_listener,
                ttl_seconds,
            )| StoreOp::Register {
                session_idx,
                vendor,
                workspace,
                description,
                conversation_id,
                metadata,
                supports_claude_channel,
                mode,
                caller_already_bound,
                secret_choice,
                has_active_listener,
                ttl_seconds,
            },
        );

    let send = (
        arb_session_idx(),
        arb_recipient_choice(),
        arb_thread_id(),
        arb_idempotency_key(),
        arb_body(),
        arb_metadata(),
        arb_ack_lease_choice(),
        arb_unread_alert_after_seconds(),
    )
        .prop_map(
            |(
                from_idx,
                to,
                thread_id,
                idempotency_key,
                body,
                metadata,
                (require_ack, ack_timeout_seconds),
                unread_alert_after_seconds,
            )| StoreOp::SendMessage {
                from_idx,
                to,
                thread_id,
                idempotency_key,
                body,
                metadata,
                require_ack,
                ack_timeout_seconds,
                unread_alert_after_seconds,
            },
        );

    let drain_unread = (
        arb_session_idx(),
        arb_backdate_ms(),
        arb_redelivery_policy(),
        any::<bool>(),
    )
        .prop_map(
            |(session_idx, backdate_ms, redelivery, verify_immediate_redrain_empty)| {
                StoreOp::DrainUnread {
                    session_idx,
                    backdate_ms,
                    redelivery,
                    verify_immediate_redrain_empty,
                }
            },
        );

    let drain_matching = (
        arb_session_idx(),
        arb_session_idx(),
        arb_thread_id(),
        arb_since_back_ms(),
        arb_backdate_ms(),
        arb_redelivery_policy(),
    )
        .prop_map(
            |(to_idx, from_idx, thread_id, since_back_ms, backdate_ms, redelivery)| {
                StoreOp::DrainMatchingReply {
                    to_idx,
                    from_idx,
                    thread_id,
                    since_back_ms,
                    backdate_ms,
                    redelivery,
                }
            },
        );

    let list_messages = (
        arb_session_idx(),
        prop::option::of(arb_session_idx()),
        arb_thread_id(),
        prop::option::of(arb_message_target()),
        prop::sample::select(HISTORY_LIMITS),
    )
        .prop_map(|(caller_idx, peer_idx, thread_id, since_target, limit)| {
            StoreOp::ListMessages {
                caller_idx,
                peer_idx,
                thread_id,
                since_target,
                limit,
            }
        });

    let revoke = (arb_session_idx(), arb_message_target())
        .prop_map(|(caller_idx, target)| StoreOp::RevokeMessage { caller_idx, target });

    let claim_due_alerts = prop::sample::select(&[0_usize, 1, 2, 5, 50][..])
        .prop_map(|limit| StoreOp::ClaimDueUnreadAlerts { limit });

    let claim_due_ack_expiry_alerts = prop::sample::select(&[0_usize, 1, 2, 5, 50][..])
        .prop_map(|limit| StoreOp::ClaimDueAckExpiryAlerts { limit });

    let get_message = (arb_session_idx(), arb_message_target())
        .prop_map(|(caller_idx, target)| StoreOp::GetMessage { caller_idx, target });

    let ack_message = (
        arb_session_idx(),
        arb_message_target(),
        arb_ack_status(),
        arb_ack_note(),
    )
        .prop_map(|(caller_idx, target, status, note)| StoreOp::AckMessage {
            caller_idx,
            target,
            status,
            note,
        });

    let advance = prop::sample::select(CLOCK_DELTAS_MS)
        .prop_map(|delta_ms| StoreOp::AdvanceClock { delta_ms });

    let exit = arb_session_idx().prop_map(|session_idx| StoreOp::MarkSessionExited { session_idx });

    let list_sessions =
        arb_ttl_seconds().prop_map(|ttl_seconds| StoreOp::ListSessions { ttl_seconds });

    let activity_snapshot = (
        prop::sample::select(ACTIVITY_WINDOW_BUCKETS_SECS),
        any::<bool>(),
        prop::sample::select(ACTIVITY_LIMITS),
        arb_ttl_seconds(),
    )
        .prop_map(|(window_seconds, waiting_only, limit, ttl_seconds)| {
            StoreOp::ActivitySnapshot {
                window_seconds,
                waiting_only,
                limit,
                ttl_seconds,
            }
        });

    let prune = arb_ttl_seconds().prop_map(|ttl_seconds| StoreOp::PruneExpired { ttl_seconds });

    let save_mcp = (
        arb_mcp_idx(),
        0..MCP_INIT_PAYLOADS.len(),
        prop::option::of(arb_session_idx()),
    )
        .prop_map(
            |(mcp_idx, payload_idx, bound_session_idx)| StoreOp::SaveMcpSession {
                mcp_idx,
                payload_idx,
                bound_session_idx,
            },
        );

    let bind_mcp = (arb_mcp_idx(), arb_session_idx()).prop_map(|(mcp_idx, session_idx)| {
        StoreOp::BindMcpSession {
            mcp_idx,
            session_idx,
        }
    });

    let delete_mcp = arb_mcp_idx().prop_map(|mcp_idx| StoreOp::DeleteMcpSession { mcp_idx });

    let restart_weight = if include_restart { 3 } else { 0 };

    let mut branches: Vec<(u32, BoxedStrategy<StoreOp>)> = vec![
        (14, register.boxed()),
        (16, send.boxed()),
        (8, drain_unread.boxed()),
        (8, drain_matching.boxed()),
        (8, list_messages.boxed()),
        (6, get_message.boxed()),
        (8, ack_message.boxed()),
        (6, revoke.boxed()),
        (8, claim_due_alerts.boxed()),
        (8, claim_due_ack_expiry_alerts.boxed()),
        (6, advance.boxed()),
        (4, exit.boxed()),
        (4, list_sessions.boxed()),
        (6, activity_snapshot.boxed()),
        (4, prune.boxed()),
        (3, save_mcp.boxed()),
        (2, bind_mcp.boxed()),
        (2, delete_mcp.boxed()),
    ];
    if restart_weight > 0 {
        branches.push((restart_weight, Just(StoreOp::Restart).boxed()));
    }
    prop::strategy::Union::new_weighted(branches).boxed()
}

/// Strategy generating a sequence of [`StoreOp`] steps of length in `len`.
pub fn arb_store_ops(
    len: RangeInclusive<usize>,
    include_restart: bool,
) -> impl Strategy<Value = Vec<StoreOp>> {
    prop::collection::vec(arb_store_op(include_restart), len)
}

fn arb_ack_lease_choice() -> impl Strategy<Value = (bool, Option<u64>)> {
    prop_oneof![
        6 => Just((false, None)),
        5 => Just((true, Some(5))),
        3 => Just((true, Some(10))),
        1 => Just((true, Some(0))),
        1 => Just((true, None)),
        1 => Just((false, Some(5))),
    ]
}

fn arb_unread_alert_after_seconds() -> impl Strategy<Value = Option<u64>> {
    prop_oneof![
        4 => Just(None),
        2 => Just(Some(0)),
        4 => Just(Some(5)),
        3 => Just(Some(10)),
        2 => Just(Some(30)),
    ]
}

fn arb_redelivery_policy() -> impl Strategy<Value = RedeliveryPolicy> {
    prop_oneof![
        4 => Just(RedeliveryPolicy::DISABLED),
        2 => Just(RedeliveryPolicy::enabled(1)),
        4 => Just(RedeliveryPolicy::enabled(2)),
        4 => Just(RedeliveryPolicy::enabled(3)),
    ]
}
