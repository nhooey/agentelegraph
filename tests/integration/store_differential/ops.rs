//! Randomized `StoreOp` model and `proptest` strategies for differential `BrokerStore` testing.
//!
//! Designed as a pure, backend-agnostic operation vocabulary so future `BrokerStore` extensions
//! (Plan `12` acks/leases/activity, Plans `04`/`05`/`10` migrations, and Plan `08` external
//! `StorageBackend` plugins) can add new variants and reuse the same generator patterns.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;

use agentelegraph::core::{
    AckState, AckStatus, AlertSweepKind, ClientVendor, DeliveryState, EnvelopeId,
    FederationEnvelopeKind, Harness, IdempotencyKey, MAX_ACK_NOTE_BYTES, MAX_CONVERSATION_ID_BYTES,
    MAX_HISTORY_LIMIT, MAX_QUERY_LIMIT, MAX_SESSION_METADATA_ENTRIES,
    MAX_SESSION_METADATA_KEY_BYTES, MAX_SESSION_METADATA_VALUE_BYTES, MessageFilter, NodeId,
    QuerySort, QueryView, RecipientStatus, RedeliveryPolicy, RegisterMode, SessionId,
    SessionSecret, SessionSelector, StaticIdentityPolicy, SummaryGroupBy, TimestampMs,
};
use agentelegraph::storage::CallerAwarenessOrder;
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

/// Bounded pool of federated peer node IDs exercised by outbox/ingest/relay operations.
pub const NODE_IDS: &[&str] = &["node-a", "node-b", "relay-1"];

/// Bounded pool of host-qualified remote session addresses (`session@node`).
pub const REMOTE_SESSIONS: &[&str] = &["rem-1@node-b", "rem-2@node-a", "rem-3@relay-1"];

/// Small counter pool for deterministic UUIDv7 [`EnvelopeId`] construction so proptest triggers
/// frequent replay deduplication and duplicate-envelope edge cases.
const ENVELOPE_COUNTERS: &[u64] = &[1, 2, 3, 4, 5, 6];

/// Bounded pool of idempotency keys (small to trigger frequent retries and conflicts).
const IDEMPOTENCY_KEYS: &[&str] = &["idem-1", "idem-2", "idem-3"];

/// Meaningful clock deltas spanning negative (non-monotonic / `now = 0`), sub-second, and TTL boundaries.
const CLOCK_DELTAS_MS: &[i64] = &[
    -100_000, -5_000, -1, 0, 1, 50, 500, 4_999, 5_000, 5_001, 9_999, 10_000, 10_001, 60_001,
];

/// TTL values (seconds) spanning zero, short, standard, and `u64::MAX` windows.
pub const TTL_BUCKETS_SECS: &[u64] = &[0, 5, 10, 60, u64::MAX];

/// History query limits testing zero, small pages, defaults, and clamping above `MAX_HISTORY_LIMIT`.
const HISTORY_LIMITS: &[usize] = &[0, 1, 2, 5, 50, MAX_HISTORY_LIMIT + 15];

/// Uniform query limits testing invalid zero, small pages, omitted default, and above-max bounds.
const QUERY_LIMITS: &[Option<usize>] = &[
    None,
    Some(0),
    Some(1),
    Some(2),
    Some(5),
    Some(50),
    Some(MAX_QUERY_LIMIT + 1),
];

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

/// Parses a static test fixture node ID.
pub fn parse_node_id(raw: &str) -> NodeId {
    NodeId::parse(raw).unwrap()
}

/// Constructs a deterministic RFC 9562 UUIDv7 [`EnvelopeId`] from a fixed timestamp and counter.
pub fn make_envelope_id(counter: u64) -> EnvelopeId {
    EnvelopeId::from_timestamp_and_counter(TimestampMs::new(10_000).unwrap(), counter).unwrap()
}

/// Dynamic selector for a `federation_outbox` entry ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxTarget {
    Earliest,
    Latest,
    ByIndex(usize),
    Unknown(i64),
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
        reverse_sync_node_idx: Option<usize>,
    },
    DrainMatchingReply {
        to_idx: usize,
        from_idx: usize,
        thread_id: Option<String>,
        since_back_ms: i64,
        backdate_ms: i64,
        redelivery: RedeliveryPolicy,
        reverse_sync_node_idx: Option<usize>,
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
        reverse_sync_node_idx: Option<usize>,
    },
    ListSessions {
        ttl_seconds: u64,
    },
    Query {
        view: QueryView,
        sessions: Option<Box<SessionSelector>>,
        messages: Option<Box<MessageFilter>>,
        since_target: Option<MessageTarget>,
        created_after_back_ms: Option<i64>,
        created_before_back_ms: Option<i64>,
        delivered_after_back_ms: Option<i64>,
        delivered_before_back_ms: Option<i64>,
        group_by: Option<SummaryGroupBy>,
        sort: Option<QuerySort>,
        limit: Option<usize>,
        include_body: bool,
        caller_idx: Option<usize>,
        default_ttl_seconds: u64,
        default_exclude_self: bool,
        active_listener_mask: u8,
    },
    CallerAwareness {
        session_idx: usize,
        session_ttl_seconds: u64,
        min_age_seconds: u64,
        max_items: usize,
        order: CallerAwarenessOrder,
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
    ClaimAndEnqueueDueAlerts {
        kind: AlertSweepKind,
        limit: usize,
        session_ttl_seconds: u64,
        active_listener_mask: u8,
    },
    MarkOutboundUnreadSurfaced {
        from_idx: usize,
        targets: Vec<MessageTarget>,
    },
    ClaimResolvedOutboundUnreads {
        from_idx: usize,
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
    EnqueueFederatedSend {
        from_idx: usize,
        remote_to_idx: usize,
        origin_node_idx: usize,
        target_node_idx: usize,
        next_hop_node_idx: usize,
        envelope_counter: u64,
        thread_id: Option<String>,
        idempotency_key: Option<String>,
        body: String,
        metadata: BTreeMap<String, String>,
        require_ack: bool,
        ack_timeout_seconds: Option<u64>,
        unread_alert_after_seconds: Option<u64>,
        payload_json: String,
    },
    IngestFederatedMessage {
        origin_node_idx: usize,
        origin_message_id: Option<i64>,
        envelope_counter: u64,
        remote_from_idx: usize,
        to: RecipientChoice,
        thread_id: Option<String>,
        body: String,
        metadata: BTreeMap<String, String>,
        require_ack: bool,
        ack_timeout_seconds: Option<u64>,
    },
    EnqueueRelayEnvelope {
        envelope_kind: FederationEnvelopeKind,
        origin_node_idx: usize,
        target_node_idx: usize,
        next_hop_node_idx: usize,
        origin_message_id: Option<i64>,
        envelope_counter: u64,
        payload_json: String,
    },
    ClaimDueOutboxEntries {
        next_hop_node_idx: Option<usize>,
        claim_lease_ms: u64,
        limit: usize,
    },
    MarkOutboxDelivered {
        target: OutboxTarget,
        destination_confirmed: bool,
        next_hop_node_idx: Option<usize>,
    },
    MarkOutboxRetry {
        target: OutboxTarget,
        backoff_ms: u64,
        last_error: String,
        next_hop_node_idx: Option<usize>,
    },
    MarkOutboxFailed {
        target: OutboxTarget,
        last_error: String,
    },
    PullRelayEnvelopes {
        target_node_idx: usize,
        after_target: Option<OutboxTarget>,
        limit: usize,
    },
    AckRelayEnvelopes {
        target_node_idx: usize,
        targets: Vec<OutboxTarget>,
    },
    RevokeMessageWithRouting {
        caller_idx: usize,
        target: MessageTarget,
        remote_next_hop_idx: Option<usize>,
        relayed_next_hop_idx: Option<usize>,
        paired_outbox_in_flight: bool,
    },
    ApplyDeliveryReceipt {
        local_node_idx: usize,
        reporting_node_idx: usize,
        envelope_counter: u64,
        revoke_outbox: Option<OutboxTarget>,
        delivered_back_ms: i64,
    },
    ApplyFederatedAck {
        local_node_idx: usize,
        reporting_node_idx: usize,
        envelope_counter: u64,
        ack_status: AckStatus,
        ack_note: Option<String>,
        updated_back_ms: i64,
        delivered_back_ms: Option<i64>,
    },
    ApplyRemoteRevokeRequest {
        origin_node_idx: usize,
        envelope_counter: u64,
        local_node_idx: Option<usize>,
        next_hop_idx: usize,
        enqueue_reverse_confirm: bool,
    },
    ReconcileOriginRevoke {
        local_node_idx: usize,
        reporting_node_idx: Option<usize>,
        envelope_counter: u64,
        revoke_outbox: Option<OutboxTarget>,
    },
    CancelRelayMessageOrEnqueueRevoke {
        origin_node_idx: usize,
        target_node_idx: usize,
        original_envelope_counter: u64,
        revoke_envelope_counter: u64,
        origin_message_id: Option<i64>,
        payload_json: String,
        buffered_message_in_flight_or_pulled: bool,
    },
    SettleAbortedSendWithQueuedRevoke {
        target: OutboxTarget,
    },
    Restart,
}

fn arb_session_idx() -> impl Strategy<Value = usize> {
    0..ALL_SESSIONS.len()
}

fn arb_mcp_idx() -> impl Strategy<Value = usize> {
    0..MCP_SESSIONS.len()
}

fn arb_node_idx() -> impl Strategy<Value = usize> {
    0..NODE_IDS.len()
}

fn arb_remote_session_idx() -> impl Strategy<Value = usize> {
    0..REMOTE_SESSIONS.len()
}

fn arb_envelope_counter() -> impl Strategy<Value = u64> {
    prop::sample::select(ENVELOPE_COUNTERS)
}

fn arb_envelope_kind() -> impl Strategy<Value = FederationEnvelopeKind> {
    prop_oneof![
        4 => Just(FederationEnvelopeKind::Message),
        2 => Just(FederationEnvelopeKind::DeliveryReceipt),
        2 => Just(FederationEnvelopeKind::Ack),
        2 => Just(FederationEnvelopeKind::Revoke),
    ]
}

fn arb_outbox_target() -> impl Strategy<Value = OutboxTarget> {
    prop_oneof![
        3 => Just(OutboxTarget::Earliest),
        4 => Just(OutboxTarget::Latest),
        3 => (0usize..8).prop_map(OutboxTarget::ByIndex),
        1 => Just(OutboxTarget::Unknown(999_999)),
    ]
}

fn arb_outbox_payload_json() -> impl Strategy<Value = String> {
    prop_oneof![
        6 => Just(r#"{"kind":"message","body":"hello"}"#.to_owned()),
        4 => Just(r#"{"kind":"revoke","reason":"cancelled"}"#.to_owned()),
        1 => Just("   ".to_owned()),
        1 => Just("{invalid".to_owned()),
    ]
}

fn arb_outbox_error() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => Just("timeout".to_owned()),
        3 => Just("  503 service unavailable  ".to_owned()),
        2 => Just("403 policy denied".to_owned()),
        1 => Just("   ".to_owned()),
    ]
}

fn arb_vendor() -> impl Strategy<Value = ClientVendor> {
    prop_oneof![
        3 => Just(ClientVendor::Known(Harness::Antigravity)),
        3 => Just(ClientVendor::Known(Harness::ClaudeCode)),
        3 => Just(ClientVendor::Known(Harness::Codex)),
        3 => Just(ClientVendor::Known(Harness::OpenCode)),
        2 => Just(ClientVendor::Other("custom-agent".to_owned())),
        2 => Just(ClientVendor::Other("codex".to_owned())),
        1 => Just(ClientVendor::Other(String::new())),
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
        Just("tmux_pane".to_owned()),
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
        prop::option::of(arb_node_idx()),
    )
        .prop_map(
            |(
                session_idx,
                backdate_ms,
                redelivery,
                verify_immediate_redrain_empty,
                reverse_sync_node_idx,
            )| StoreOp::DrainUnread {
                session_idx,
                backdate_ms,
                redelivery,
                verify_immediate_redrain_empty,
                reverse_sync_node_idx,
            },
        );

    let drain_matching = (
        arb_session_idx(),
        arb_session_idx(),
        arb_thread_id(),
        arb_since_back_ms(),
        arb_backdate_ms(),
        arb_redelivery_policy(),
        prop::option::of(arb_node_idx()),
    )
        .prop_map(
            |(
                to_idx,
                from_idx,
                thread_id,
                since_back_ms,
                backdate_ms,
                redelivery,
                reverse_sync_node_idx,
            )| StoreOp::DrainMatchingReply {
                to_idx,
                from_idx,
                thread_id,
                since_back_ms,
                backdate_ms,
                redelivery,
                reverse_sync_node_idx,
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

    let claim_and_enqueue_due_alerts = (
        prop_oneof![
            Just(AlertSweepKind::UnreadTimeout),
            Just(AlertSweepKind::AckExpiry),
        ],
        prop::sample::select(&[0_usize, 1, 2, 5, 20][..]),
        arb_ttl_seconds(),
        any::<u8>(),
    )
        .prop_map(|(kind, limit, session_ttl_seconds, active_listener_mask)| {
            StoreOp::ClaimAndEnqueueDueAlerts {
                kind,
                limit,
                session_ttl_seconds,
                active_listener_mask,
            }
        });

    let mark_outbound_unread_surfaced = (
        arb_session_idx(),
        prop::collection::vec(arb_message_target(), 0..=4),
    )
        .prop_map(|(from_idx, targets)| StoreOp::MarkOutboundUnreadSurfaced { from_idx, targets });

    let claim_resolved_outbound_unreads =
        arb_session_idx().prop_map(|from_idx| StoreOp::ClaimResolvedOutboundUnreads { from_idx });

    let get_message = (arb_session_idx(), arb_message_target())
        .prop_map(|(caller_idx, target)| StoreOp::GetMessage { caller_idx, target });

    let ack_message = (
        arb_session_idx(),
        arb_message_target(),
        arb_ack_status(),
        arb_ack_note(),
        prop::option::of(arb_node_idx()),
    )
        .prop_map(
            |(caller_idx, target, status, note, reverse_sync_node_idx)| StoreOp::AckMessage {
                caller_idx,
                target,
                status,
                note,
                reverse_sync_node_idx,
            },
        );

    let advance = prop::sample::select(CLOCK_DELTAS_MS)
        .prop_map(|delta_ms| StoreOp::AdvanceClock { delta_ms });

    let exit = arb_session_idx().prop_map(|session_idx| StoreOp::MarkSessionExited { session_idx });

    let list_sessions =
        arb_ttl_seconds().prop_map(|ttl_seconds| StoreOp::ListSessions { ttl_seconds });

    let query = arb_query_op();
    let caller_awareness = (
        arb_session_idx(),
        arb_ttl_seconds(),
        prop::sample::select(&[0_u64, 1, 5, 10, 60, u64::MAX][..]),
        prop::sample::select(&[0_usize, 1, 2, 5, 20][..]),
        prop_oneof![
            Just(CallerAwarenessOrder::OldestFirst),
            Just(CallerAwarenessOrder::NewestFirst),
        ],
    )
        .prop_map(
            |(session_idx, session_ttl_seconds, min_age_seconds, max_items, order)| {
                StoreOp::CallerAwareness {
                    session_idx,
                    session_ttl_seconds,
                    min_age_seconds,
                    max_items,
                    order,
                }
            },
        );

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

    let enqueue_fed_send = (
        (
            arb_session_idx(),
            arb_remote_session_idx(),
            arb_node_idx(),
            arb_node_idx(),
            arb_node_idx(),
            arb_envelope_counter(),
        ),
        (
            arb_thread_id(),
            arb_idempotency_key(),
            arb_body(),
            arb_metadata(),
            arb_ack_lease_choice(),
            arb_unread_alert_after_seconds(),
            arb_outbox_payload_json(),
        ),
    )
        .prop_map(
            |(
                (
                    from_idx,
                    remote_to_idx,
                    origin_node_idx,
                    target_node_idx,
                    next_hop_node_idx,
                    envelope_counter,
                ),
                (
                    thread_id,
                    idempotency_key,
                    body,
                    metadata,
                    (require_ack, ack_timeout_seconds),
                    unread_alert_after_seconds,
                    payload_json,
                ),
            )| StoreOp::EnqueueFederatedSend {
                from_idx,
                remote_to_idx,
                origin_node_idx,
                target_node_idx,
                next_hop_node_idx,
                envelope_counter,
                thread_id,
                idempotency_key,
                body,
                metadata,
                require_ack,
                ack_timeout_seconds,
                unread_alert_after_seconds,
                payload_json,
            },
        );

    let ingest_fed = (
        arb_node_idx(),
        prop::option::of(prop::sample::select(&[1_i64, 7, 42][..])),
        arb_envelope_counter(),
        arb_remote_session_idx(),
        arb_recipient_choice(),
        arb_thread_id(),
        arb_body(),
        arb_metadata(),
        arb_ack_lease_choice(),
    )
        .prop_map(
            |(
                origin_node_idx,
                origin_message_id,
                envelope_counter,
                remote_from_idx,
                to,
                thread_id,
                body,
                metadata,
                (require_ack, ack_timeout_seconds),
            )| StoreOp::IngestFederatedMessage {
                origin_node_idx,
                origin_message_id,
                envelope_counter,
                remote_from_idx,
                to,
                thread_id,
                body,
                metadata,
                require_ack,
                ack_timeout_seconds,
            },
        );

    let enqueue_relay = (
        arb_envelope_kind(),
        arb_node_idx(),
        arb_node_idx(),
        arb_node_idx(),
        prop::option::of(prop::sample::select(&[1_i64, 9][..])),
        arb_envelope_counter(),
        arb_outbox_payload_json(),
    )
        .prop_map(
            |(
                envelope_kind,
                origin_node_idx,
                target_node_idx,
                next_hop_node_idx,
                origin_message_id,
                envelope_counter,
                payload_json,
            )| StoreOp::EnqueueRelayEnvelope {
                envelope_kind,
                origin_node_idx,
                target_node_idx,
                next_hop_node_idx,
                origin_message_id,
                envelope_counter,
                payload_json,
            },
        );

    let claim_outbox = (
        prop::option::of(arb_node_idx()),
        prop::sample::select(&[0_u64, 500, 5_000][..]),
        prop::sample::select(&[0_usize, 1, 2, 5, 20][..]),
    )
        .prop_map(|(next_hop_node_idx, claim_lease_ms, limit)| {
            StoreOp::ClaimDueOutboxEntries {
                next_hop_node_idx,
                claim_lease_ms,
                limit,
            }
        });

    let mark_outbox_delivered = (
        arb_outbox_target(),
        any::<bool>(),
        prop::option::of(arb_node_idx()),
    )
        .prop_map(|(target, destination_confirmed, next_hop_node_idx)| {
            StoreOp::MarkOutboxDelivered {
                target,
                destination_confirmed,
                next_hop_node_idx,
            }
        });

    let mark_outbox_retry = (
        arb_outbox_target(),
        prop::sample::select(&[0_u64, 1_000, 10_000][..]),
        arb_outbox_error(),
        prop::option::of(arb_node_idx()),
    )
        .prop_map(|(target, backoff_ms, last_error, next_hop_node_idx)| {
            StoreOp::MarkOutboxRetry {
                target,
                backoff_ms,
                last_error,
                next_hop_node_idx,
            }
        });

    let mark_outbox_failed = (arb_outbox_target(), arb_outbox_error())
        .prop_map(|(target, last_error)| StoreOp::MarkOutboxFailed { target, last_error });

    let pull_relay = (
        arb_node_idx(),
        prop::option::of(arb_outbox_target()),
        prop::sample::select(&[0_usize, 1, 2, 10][..]),
    )
        .prop_map(
            |(target_node_idx, after_target, limit)| StoreOp::PullRelayEnvelopes {
                target_node_idx,
                after_target,
                limit,
            },
        );

    let ack_relay = (
        arb_node_idx(),
        prop::collection::vec(arb_outbox_target(), 0..=4),
    )
        .prop_map(|(target_node_idx, targets)| StoreOp::AckRelayEnvelopes {
            target_node_idx,
            targets,
        });

    let revoke_with_routing = (
        arb_session_idx(),
        arb_message_target(),
        prop::option::of(arb_node_idx()),
        prop::option::of(arb_node_idx()),
        any::<bool>(),
    )
        .prop_map(
            |(
                caller_idx,
                target,
                remote_next_hop_idx,
                relayed_next_hop_idx,
                paired_outbox_in_flight,
            )| {
                StoreOp::RevokeMessageWithRouting {
                    caller_idx,
                    target,
                    remote_next_hop_idx,
                    relayed_next_hop_idx,
                    paired_outbox_in_flight,
                }
            },
        );

    let apply_delivery_receipt = (
        arb_node_idx(),
        arb_node_idx(),
        arb_envelope_counter(),
        prop::option::of(arb_outbox_target()),
        arb_backdate_ms(),
    )
        .prop_map(
            |(
                local_node_idx,
                reporting_node_idx,
                envelope_counter,
                revoke_outbox,
                delivered_back_ms,
            )| {
                StoreOp::ApplyDeliveryReceipt {
                    local_node_idx,
                    reporting_node_idx,
                    envelope_counter,
                    revoke_outbox,
                    delivered_back_ms,
                }
            },
        );

    let apply_federated_ack = (
        arb_node_idx(),
        arb_node_idx(),
        arb_envelope_counter(),
        arb_ack_status(),
        arb_ack_note(),
        arb_backdate_ms(),
        prop::option::of(arb_backdate_ms()),
    )
        .prop_map(
            |(
                local_node_idx,
                reporting_node_idx,
                envelope_counter,
                ack_status,
                ack_note,
                updated_back_ms,
                delivered_back_ms,
            )| StoreOp::ApplyFederatedAck {
                local_node_idx,
                reporting_node_idx,
                envelope_counter,
                ack_status,
                ack_note,
                updated_back_ms,
                delivered_back_ms,
            },
        );

    let apply_remote_revoke = (
        arb_node_idx(),
        arb_envelope_counter(),
        prop::option::of(arb_node_idx()),
        arb_node_idx(),
        any::<bool>(),
    )
        .prop_map(
            |(
                origin_node_idx,
                envelope_counter,
                local_node_idx,
                next_hop_idx,
                enqueue_reverse_confirm,
            )| StoreOp::ApplyRemoteRevokeRequest {
                origin_node_idx,
                envelope_counter,
                local_node_idx,
                next_hop_idx,
                enqueue_reverse_confirm,
            },
        );

    let reconcile_origin_revoke = (
        arb_node_idx(),
        prop::option::of(arb_node_idx()),
        arb_envelope_counter(),
        prop::option::of(arb_outbox_target()),
    )
        .prop_map(
            |(local_node_idx, reporting_node_idx, envelope_counter, revoke_outbox)| {
                StoreOp::ReconcileOriginRevoke {
                    local_node_idx,
                    reporting_node_idx,
                    envelope_counter,
                    revoke_outbox,
                }
            },
        );

    let cancel_relay_or_revoke = (
        arb_node_idx(),
        arb_node_idx(),
        arb_envelope_counter(),
        arb_envelope_counter(),
        prop::option::of(prop::sample::select(&[1_i64, 9][..])),
        arb_outbox_payload_json(),
        any::<bool>(),
    )
        .prop_map(
            |(
                origin_node_idx,
                target_node_idx,
                original_envelope_counter,
                revoke_envelope_counter,
                origin_message_id,
                payload_json,
                buffered_message_in_flight_or_pulled,
            )| StoreOp::CancelRelayMessageOrEnqueueRevoke {
                origin_node_idx,
                target_node_idx,
                original_envelope_counter,
                revoke_envelope_counter,
                origin_message_id,
                payload_json,
                buffered_message_in_flight_or_pulled,
            },
        );

    let settle_aborted_send = arb_outbox_target()
        .prop_map(|target| StoreOp::SettleAbortedSendWithQueuedRevoke { target });

    let restart_weight = if include_restart { 3 } else { 0 };

    let mut branches: Vec<(u32, BoxedStrategy<StoreOp>)> = vec![
        (18, register.boxed()),
        (16, send.boxed()),
        (8, enqueue_fed_send.boxed()),
        (8, ingest_fed.boxed()),
        (6, enqueue_relay.boxed()),
        (6, claim_outbox.boxed()),
        (6, mark_outbox_delivered.boxed()),
        (5, mark_outbox_retry.boxed()),
        (4, mark_outbox_failed.boxed()),
        (5, pull_relay.boxed()),
        (5, ack_relay.boxed()),
        (5, revoke_with_routing.boxed()),
        (6, apply_delivery_receipt.boxed()),
        (6, apply_federated_ack.boxed()),
        (5, apply_remote_revoke.boxed()),
        (5, reconcile_origin_revoke.boxed()),
        (5, cancel_relay_or_revoke.boxed()),
        (4, settle_aborted_send.boxed()),
        (8, drain_unread.boxed()),
        (8, drain_matching.boxed()),
        (8, list_messages.boxed()),
        (6, get_message.boxed()),
        (8, ack_message.boxed()),
        (6, revoke.boxed()),
        (8, claim_due_alerts.boxed()),
        (8, claim_due_ack_expiry_alerts.boxed()),
        (8, claim_and_enqueue_due_alerts.boxed()),
        (10, mark_outbound_unread_surfaced.boxed()),
        (10, claim_resolved_outbound_unreads.boxed()),
        (6, advance.boxed()),
        (7, exit.boxed()),
        (4, list_sessions.boxed()),
        (14, query.boxed()),
        (8, caller_awareness.boxed()),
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

fn arb_session_pattern() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        5 => Just(None),
        2 => Just(Some("alpha".to_owned())),
        2 => Just(Some("beta".to_owned())),
        2 => Just(Some("static-*".to_owned())),
        2 => Just(Some("rem-*".to_owned())),
        1 => Just(Some("*@node-b".to_owned())),
        1 => Just(Some("rem-1@node-b".to_owned())),
        1 => Just(Some("?????".to_owned())),
        1 => Just(Some("*a*".to_owned())),
    ]
}

fn arb_workspace_pattern() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        5 => Just(None),
        2 => Just(Some("/repo/a".to_owned())),
        2 => Just(Some("/repo/*".to_owned())),
        1 => Just(Some("*/b".to_owned())),
    ]
}

fn arb_conversation_pattern() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        6 => Just(None),
        2 => Just(Some("conv-*".to_owned())),
        1 => Just(Some("conv-alpha-1".to_owned())),
    ]
}

fn arb_thread_pattern() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        5 => Just(None),
        2 => Just(Some("t1".to_owned())),
        2 => Just(Some("t?".to_owned())),
        1 => Just(Some("*".to_owned())),
    ]
}

fn arb_recipient_status_vec() -> impl Strategy<Value = Vec<RecipientStatus>> {
    prop_oneof![
        4 => Just(Vec::new()),
        2 => Just(vec![RecipientStatus::Listening]),
        2 => Just(vec![RecipientStatus::Idle]),
        2 => Just(vec![RecipientStatus::Stale]),
        2 => Just(vec![RecipientStatus::Listening, RecipientStatus::Stale]),
        1 => Just(vec![RecipientStatus::Listening, RecipientStatus::Idle, RecipientStatus::Stale]),
    ]
}

fn arb_delivery_state_vec() -> impl Strategy<Value = Vec<DeliveryState>> {
    prop_oneof![
        4 => Just(Vec::new()),
        2 => Just(vec![DeliveryState::QueuedForPeer]),
        2 => Just(vec![DeliveryState::Pending]),
        2 => Just(vec![DeliveryState::Delivered]),
        1 => Just(vec![DeliveryState::Revoked]),
        2 => Just(vec![DeliveryState::QueuedForPeer, DeliveryState::Pending]),
        2 => Just(vec![DeliveryState::Pending, DeliveryState::Delivered]),
    ]
}

fn arb_ack_state_vec() -> impl Strategy<Value = Vec<AckState>> {
    prop_oneof![
        5 => Just(Vec::new()),
        2 => Just(vec![AckState::Unacked]),
        2 => Just(vec![AckState::Accepted, AckState::Started]),
        1 => Just(vec![AckState::Finished, AckState::Failed]),
    ]
}

fn arb_session_selector() -> impl Strategy<Value = SessionSelector> {
    let vendors = prop_oneof![
        5 => Just(Vec::new()),
        2 => Just(vec![ClientVendor::Known(Harness::Codex)]),
        2 => Just(vec![ClientVendor::Other("codex".to_owned())]),
        2 => Just(vec![ClientVendor::Known(Harness::ClaudeCode), ClientVendor::Other("custom-agent".to_owned())]),
    ];
    let modes = prop_oneof![
        5 => Just(Vec::new()),
        2 => Just(vec![RegisterMode::Listen]),
        2 => Just(vec![RegisterMode::OnDemand, RegisterMode::SendOnly]),
    ];
    let exclude_sessions = prop_oneof![
        6 => Just(Vec::new()),
        2 => Just(vec!["alpha".to_owned()]),
        1 => Just(vec!["  beta  ".to_owned(), "   ".to_owned()]),
    ];
    let last_seen_within = prop::option::of(prop::sample::select(&[0_u64, 5, 60, u64::MAX][..]));

    (
        arb_session_pattern(),
        arb_conversation_pattern(),
        vendors,
        arb_workspace_pattern(),
        modes,
        arb_recipient_status_vec(),
        prop::option::of(any::<bool>()),
        exclude_sessions,
        prop::option::of(arb_ttl_seconds()),
        last_seen_within,
    )
        .prop_map(
            |(
                session_id,
                conversation_id,
                vendor,
                workspace,
                mode,
                status,
                exclude_self,
                exclude_sessions,
                ttl_seconds,
                last_seen_within_seconds,
            )| SessionSelector {
                session_id,
                conversation_id,
                vendor,
                workspace,
                mode,
                status,
                exclude_self,
                exclude_sessions,
                ttl_seconds,
                last_seen_within_seconds,
            },
        )
}

fn arb_message_filter_base() -> impl Strategy<Value = MessageFilter> {
    let age_opt = prop::option::of(prop::sample::select(&[0_u64, 1, 5, 10, 60, u64::MAX][..]));
    (
        arb_session_pattern(),
        arb_session_pattern(),
        arb_session_pattern(),
        arb_thread_pattern(),
        arb_delivery_state_vec(),
        age_opt.clone(),
        age_opt,
        arb_recipient_status_vec(),
        arb_recipient_status_vec(),
        arb_ack_state_vec(),
        prop::option::of(any::<bool>()),
    )
        .prop_map(
            |(
                from_session,
                to_session,
                peer,
                thread_id,
                state,
                min_age_seconds,
                max_age_seconds,
                sender_status,
                recipient_status,
                ack_state,
                ack_expired,
            )| MessageFilter {
                from_session,
                to_session,
                peer,
                thread_id,
                since_id: None,
                state,
                created_after_ms: None,
                created_before_ms: None,
                delivered_after_ms: None,
                delivered_before_ms: None,
                min_age_seconds,
                max_age_seconds,
                sender_status,
                recipient_status,
                ack_state,
                ack_expired,
            },
        )
}

fn arb_query_sort() -> impl Strategy<Value = Option<QuerySort>> {
    prop_oneof![
        3 => Just(None),
        2 => Just(Some(QuerySort::IdAsc)),
        2 => Just(Some(QuerySort::CreatedAsc)),
        2 => Just(Some(QuerySort::CreatedDesc)),
        2 => Just(Some(QuerySort::AgeDesc)),
        2 => Just(Some(QuerySort::SessionIdAsc)),
        2 => Just(Some(QuerySort::LastSeenDesc)),
    ]
}

fn arb_query_view() -> impl Strategy<Value = QueryView> {
    prop_oneof![
        Just(QueryView::Sessions),
        Just(QueryView::Messages),
        Just(QueryView::Threads),
        Just(QueryView::Summary),
    ]
}

fn arb_summary_group_by() -> impl Strategy<Value = Option<SummaryGroupBy>> {
    prop_oneof![
        2 => Just(None),
        2 => Just(Some(SummaryGroupBy::UnreadBySender)),
        2 => Just(Some(SummaryGroupBy::UnreadByRecipient)),
        2 => Just(Some(SummaryGroupBy::CountsByState)),
        2 => Just(Some(SummaryGroupBy::CountsByVendor)),
    ]
}

fn arb_time_back_ms() -> impl Strategy<Value = Option<i64>> {
    prop_oneof![
        6 => Just(None),
        2 => Just(Some(0_i64)),
        2 => Just(Some(500_i64)),
        2 => Just(Some(10_000_i64)),
        1 => Just(Some(100_000_i64)),
    ]
}

fn arb_query_op() -> impl Strategy<Value = StoreOp> {
    let time_bounds = (
        arb_time_back_ms(),
        arb_time_back_ms(),
        arb_time_back_ms(),
        arb_time_back_ms(),
    );
    let ctx_part = (
        prop::option::of(arb_session_idx()),
        arb_ttl_seconds(),
        any::<bool>(),
        0_u8..(1_u8 << ALL_SESSIONS.len()),
    );
    (
        arb_query_view(),
        prop::option::of(arb_session_selector()),
        prop::option::of(arb_message_filter_base()),
        prop::option::of(arb_message_target()),
        time_bounds,
        arb_summary_group_by(),
        arb_query_sort(),
        prop::sample::select(QUERY_LIMITS),
        any::<bool>(),
        ctx_part,
    )
        .prop_map(
            |(
                view,
                sessions,
                messages,
                since_target,
                (
                    created_after_back_ms,
                    created_before_back_ms,
                    delivered_after_back_ms,
                    delivered_before_back_ms,
                ),
                group_by,
                sort,
                limit,
                include_body,
                (caller_idx, default_ttl_seconds, default_exclude_self, active_listener_mask),
            )| StoreOp::Query {
                view,
                sessions: sessions.map(Box::new),
                messages: messages.map(Box::new),
                since_target,
                created_after_back_ms,
                created_before_back_ms,
                delivered_after_back_ms,
                delivered_before_back_ms,
                group_by,
                sort,
                limit,
                include_body,
                caller_idx,
                default_ttl_seconds,
                default_exclude_self,
                active_listener_mask,
            },
        )
}
