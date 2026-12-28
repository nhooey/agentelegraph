//! Pure functional domain core for session registry, routing, and message delivery.
//!
//! Uses immutable values, algebraic data types, and deterministic collections.

pub mod alerts;
pub mod display;
pub mod env;
pub mod filter;
pub mod harness;
pub mod model;
pub mod policy;
pub mod query;
pub mod state;

pub use alerts::{
    AlertDecision, AlertSuppressionReason, AlertSweepKind, AlertSweepOutcome, SuppressedAlert,
    build_ack_timeout_alert_input, build_unread_timeout_alert_input, classify_live_session_status,
    decide_unread_alert,
};
pub use display::{
    CallerAwarenessFooter, CardRenderContext, DisplayCapability, DisplayFormat,
    InboundDisplayCapability, InboundMessageSummary, MessageCard, MultiMessageCard,
    MultiRecipientItem, OutboundAwarenessItem, OutboundAwarenessSection, PreviewMode,
    ProgrammaticRenderPolicy, RenderTarget, ResolvedOutboundAwarenessItem, SessionRow,
    append_awareness_footer, build_ack_timeout_alert_card, build_ack_timeout_alert_card_parts,
    build_broker_alert_card, build_broker_alert_card_parts, build_caller_awareness_footer,
    build_unread_alert_card, build_unread_alert_card_parts, detect_render_target,
    detect_terminal_table_target, display_capability, format_activity_snapshot,
    format_broker_alert_plain_with_style, format_broker_alert_with_style,
    format_caller_awareness_footer, format_duration_seconds, format_humantime_ms,
    format_inbound_batch_plain_summaries_with_style, format_inbound_batch_plain_with_style,
    format_inbound_message_with_style, format_inbound_plain_summary_with_style,
    format_inbound_plain_with_style, format_message_card, format_message_with_style,
    format_multi_message_card, format_multi_message_with_style,
    format_outbound_confirmation_with_state, format_outbound_confirmation_with_style,
    format_recipient_warning, format_registration_with_style,
    format_registration_with_style_and_duration, format_relative_age,
    format_revoke_with_remote_style, format_revoke_with_style, format_sessions_with_style,
    format_tool_result_card, format_unread_alert, format_unread_alert_plain_with_style,
    format_unread_alert_with_style, format_utc_timestamp, inbound_display_capability,
    parse_columns_env, render_caller_awareness_footer, render_card, render_example_exchange,
    render_example_exchange_with_width,
};
pub use env::SCRUBBED_ROLE_ENV_VARS;
pub use filter::{
    SendTarget, SessionFilter, check_recipient_count_guard, glob_match, resolve_send_target,
    resolve_send_target_for_node, validate_idempotency_key, validate_wait_reply_seconds,
};
pub use harness::{
    AGENT_CONTEXT_ENV_VARS, AntigravityAdapter, ClaudeCodeAdapter, CodexAdapter, EmbeddedAsset,
    GrokAdapter, Harness, HarnessAdapter, HarnessLaunchArgInput, HarnessPluginAssets,
    HarnessSetupKind, LiveHeadlessInput, LiveHeadlessInvocation, McpConfigSchema,
    MuxE2eLaunchFragment, MuxE2eLaunchInput, MuxE2eStagedAssetKind, MuxE2eStagedFile,
    OpenCodeAdapter, PreToolUseHookSchema, SHARED_SKILL_MD, build_headless_agy_mcp_config,
};
pub use model::{
    ALERT_KIND_ACK_TIMEOUT, ALERT_KIND_UNREAD_TIMEOUT, ALERT_META_ACK_STATE_KEY,
    ALERT_META_DELIVERY_STATE_KEY, ALERT_META_KIND_KEY, ALERT_META_ORIGINAL_MESSAGE_ID_KEY,
    ALERT_META_ORIGINAL_TO_SESSION_KEY, ALERT_META_RECIPIENT_STATUS_KEY,
    ALERT_META_WAITED_SECONDS_KEY, AckMessageInput, AckRelayEnvelopesInput, AckState, AckStatus,
    AckTimeoutAlertMeta, ActivityQuery, ActivitySnapshot, ApplyDeliveryReceiptInput,
    ApplyFederatedAckInput, ApplyRemoteRevokeRequestInput, BROKER_SYSTEM_SESSION_ID,
    ClaimOutboxEntriesInput, ClientVendor, ConversationActivityRow, DEFAULT_ACTIVITY_LIMIT,
    DEFAULT_ACTIVITY_WINDOW_SECONDS, DEFAULT_HISTORY_LIMIT, DEFAULT_SESSION_EPOCH, DeliveryState,
    DeliveryStatus, DomainError, EnqueueFederatedSendInput, EnqueueRelayEnvelopeInput, EnvelopeId,
    ExistingSession, FederationAckPayload, FederationDeliveryReceiptPayload,
    FederationEnvelopeKind, FederationOutboxEntry, FederationOutboxState, FederationRevokeAction,
    FederationRevokePayload, IdempotencyKey, IngestFederatedMessageInput, MAX_ACK_NOTE_BYTES,
    MAX_ACK_TIMEOUT_SECONDS, MAX_ACTIVITY_LIMIT, MAX_CONVERSATION_ID_BYTES, MAX_HISTORY_LIMIT,
    MAX_MESSAGE_METADATA_ENTRIES, MAX_MESSAGE_METADATA_KEY_BYTES, MAX_MESSAGE_METADATA_TOTAL_BYTES,
    MAX_MESSAGE_METADATA_VALUE_BYTES, MAX_OUTBOX_PAYLOAD_BYTES, MAX_REGISTER_RECENT_MESSAGES,
    MAX_SESSION_METADATA_ENTRIES, MAX_SESSION_METADATA_KEY_BYTES, MAX_SESSION_METADATA_VALUE_BYTES,
    MarkOutboxDeliveredInput, MarkOutboxFailedInput, MarkOutboxRetryInput, MessageBody,
    MessageHistoryQuery, MessageId, MessageRecord, NodeId, OutboxId, PeerAddress, PeerSummary,
    PullRelayEnvelopesInput, RESERVED_MESSAGE_METADATA_KEYS, RESERVED_MESSAGE_METADATA_PREFIX,
    RecipientStatus, ReconcileOriginRevokeInput, RedeliveryPolicy, RegisterInput, RegisterMode,
    RegistrationDecision, RegistrationResolution, RelayRevokeInput, ReverseRevokeReplyConfig,
    ReverseSyncContext, RevokeMessageInput, SendMessageInput, SessionId, SessionRecord,
    SessionSecret, StaticIdentityPolicy, TimestampMs, UnreadTimeoutAlertMeta, WaitingRequestRow,
    Workspace, authorize_registration, classify_stored_recipient_status, compute_ack_deadline,
    compute_unread_alert_in_seconds, decide_registration, elapsed_ms_since, is_ack_lease_expired,
    is_ack_timeout_alert, is_ack_timeout_alert_metadata, is_broker_alert, is_broker_alert_metadata,
    is_session_reclaimable, is_unread_timeout_alert, is_unread_timeout_alert_metadata,
    message_activity_at, next_ack_deadline_on_ack, normalize_optional_text,
    normalize_safe_metadata_value, resolve_ack_lease, resolve_registration,
    resolve_session_attributes, resolve_unread_alert_deadline, validate_ack_note,
    validate_ack_parts, validate_ack_timeout_seconds, validate_ack_transition,
    validate_conversation_id, validate_delivery_ack_invariants, validate_local_session_id,
    validate_message_metadata, validate_outbox_payload_json, validate_send_ack_lease,
    validate_session_metadata, validate_user_message_metadata,
};
pub use policy::{
    PolicyConfig, PolicyGrant, ROLE_SELECTOR_PREFIX, RoleBindings, evaluate_broadcast_send,
    evaluate_direct_send, evaluate_federated_direct_send, evaluate_outbound_federated_send,
    validate_policy_selector, validate_role_name,
};
pub use query::{
    CallerAwareness, CallerAwarenessOrder, CallerAwarenessRequest, CommandEnvelope,
    DEFAULT_QUERY_LIMIT, MAX_QUERY_LIMIT, MessageFilter, MessageQueryRow, PendingOutboundSummary,
    Query, QueryResponse, QuerySort, QueryView, RawCallerAwareness, RawPendingOutbound,
    ResolvedOutboundState, ResolvedOutboundSummary, SessionQueryRow, SessionSelector,
    StorageQueryContext, SummaryBucket, SummaryGroupBy, ThreadSummaryRow, age_cutoff_ms,
    is_remote_recipient_session, is_remote_sender_session, is_within_seconds, max_age_cutoff_ms,
};
pub use state::{
    AckOutcome, AckRelayEnvelopesOutcome, ApplyDeliveryReceiptOutcome, ApplyDeliveryReceiptStatus,
    ApplyFederatedAckOutcome, ApplyFederatedAckStatus, ApplyRemoteRevokeOutcome,
    ApplyRemoteRevokeStatus, BrokerState, ClaimAndEnqueueAlertsOutcome, ClaimDueAlertsOutcome,
    ClaimOutboxOutcome, ClaimReplyOutcome, ClaimResolvedOutboundOutcome, DeliverOutcome,
    EnqueueBatchOutcome, EnqueueFederatedSendOutcome, EnqueueOutboxOutcome, EnqueueOutcome,
    EnqueuedMessage, MarkOutboxDeliveredOutcome, MarkUnreadSurfacedOutcome,
    ReconcileOriginRevokeOutcome, ReconcileOriginRevokeStatus, RegisterOutcome, RelayRevokeOutcome,
    RelayRevokeStatus, RevokeOutcome, SettleAbortedSendOutcome, UpdateOutboxOutcome,
};
