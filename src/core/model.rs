//! Core domain types, validated newtypes, and message/session models.
//!
//! # Library boundary
//!
//! Constant-time secret comparison (`SessionSecret::ct_eq`) is intentionally kept as a
//! tiny `std`-only helper rather than adding a cryptography utility crate.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::core::harness::Harness;

/// Milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TimestampMs(i64);

impl TimestampMs {
    /// Creates a validated non-negative timestamp.
    pub fn new(ms: i64) -> Result<Self, DomainError> {
        if ms < 0 {
            Err(DomainError::InvalidTimestamp { value: ms })
        } else {
            Ok(Self(ms))
        }
    }

    pub const fn as_i64(self) -> i64 {
        self.0
    }

    pub fn saturating_sub_secs(self, secs: u64) -> Self {
        let delta = i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX);
        Self(self.0.saturating_sub(delta).max(0))
    }

    pub fn saturating_add_secs(self, secs: u64) -> Self {
        let delta = i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX);
        Self(self.0.saturating_add(delta))
    }
}

/// Validated non-empty identifier for an interactive agent session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(String);

impl SessionId {
    pub const MAX_LEN: usize = 128;

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidSessionId {
                reason: "session ID must not be empty".to_owned(),
            });
        }
        if trimmed.len() > Self::MAX_LEN {
            return Err(DomainError::InvalidSessionId {
                reason: format!("session ID exceeds {} bytes", Self::MAX_LEN),
            });
        }
        if trimmed.chars().any(char::is_control) {
            return Err(DomainError::InvalidSessionId {
                reason: "session ID must not contain control characters".to_owned(),
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Per-session capability secret returned on `register` and used to prove
/// session ownership across reconnects or secondary HTTP connections.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionSecret(String);

impl SessionSecret {
    pub const MAX_LEN: usize = 256;

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidSessionSecret {
                reason: "session_secret must not be empty".to_owned(),
            });
        }
        if trimmed.len() > Self::MAX_LEN {
            return Err(DomainError::InvalidSessionSecret {
                reason: format!("session_secret exceeds {} bytes", Self::MAX_LEN),
            });
        }
        if trimmed.chars().any(char::is_control) {
            return Err(DomainError::InvalidSessionSecret {
                reason: "session_secret must not contain control characters".to_owned(),
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Constant-time byte comparison to avoid leaking secret bytes via timing.
    pub fn constant_time_eq(&self, other: &Self) -> bool {
        let a = self.0.as_bytes();
        let b = other.0.as_bytes();
        if a.len() != b.len() {
            return false;
        }
        a.iter()
            .zip(b.iter())
            .fold(0_u8, |acc, (&x, &y)| acc | (x ^ y))
            == 0
    }
}

impl fmt::Debug for SessionSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionSecret(<redacted>)")
    }
}

/// Monotonic positive message identifier assigned by the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageId(i64);

impl MessageId {
    pub fn new(id: i64) -> Result<Self, DomainError> {
        if id <= 0 {
            Err(DomainError::InvalidMessageId { value: id })
        } else {
            Ok(Self(id))
        }
    }

    pub const fn as_i64(self) -> i64 {
        self.0
    }
}

impl fmt::Display for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Validated non-empty workspace path or repository label.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Workspace(String);

impl Workspace {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::EmptyWorkspace);
        }
        if trimmed == "/nix/store" || trimmed.starts_with("/nix/store/") {
            return Err(DomainError::NixStoreWorkspace {
                workspace: trimmed.to_owned(),
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for Workspace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Validated non-blank message body (preserves original whitespace and indentation).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageBody(String);

impl MessageBody {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        if raw.trim().is_empty() {
            Err(DomainError::EmptyMessageBody)
        } else {
            Ok(Self(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for MessageBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Trims an optional text field, collapsing blank strings to `None`.
pub fn normalize_optional_text(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToOwned::to_owned)
}

/// Returns `true` when a caller is authorized to refresh or re-bind an existing session
/// with `stored_secret` (either already bound on this connection or matching `provided_secret`
/// in constant time).
pub fn authorize_registration(
    caller_bound: bool,
    stored_secret: &SessionSecret,
    provided_secret: Option<&SessionSecret>,
) -> bool {
    caller_bound || provided_secret.is_some_and(|provided| stored_secret.constant_time_eq(provided))
}

/// Returns `true` when an existing session is expired (past `ttl_seconds` since `last_seen_at`
/// with no active waiter or channel subscriber) and may be reclaimed by a fresh registration.
pub fn is_session_reclaimable(
    has_active_listener: bool,
    last_seen_at: TimestampMs,
    now: TimestampMs,
    ttl_seconds: u64,
) -> bool {
    RecipientStatus::classify(has_active_listener, last_seen_at, now, ttl_seconds)
        == RecipientStatus::Stale
}

/// Existing persisted session state consulted during `register`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingSession<'a> {
    Absent,
    Present {
        registered_at: TimestampMs,
        last_seen_at: TimestampMs,
        secret: Option<&'a SessionSecret>,
    },
}

/// Pure decision produced when validating a `register` request against existing state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationDecision {
    CreateNew,
    RefreshExisting {
        registered_at: TimestampMs,
        secret: SessionSecret,
    },
    ReclaimExpired,
}

/// Resolved persistence state for a `register` operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationResolution {
    pub created: bool,
    pub registered_at: TimestampMs,
    pub session_secret: SessionSecret,
}

/// Decides whether a `register` call creates a new session, refreshes an existing one,
/// reclaims an expired session with no active listener, or fails with
/// `DomainError::UnauthorizedSession`.
pub fn decide_registration(
    existing: ExistingSession<'_>,
    input: &RegisterInput,
) -> Result<RegistrationDecision, DomainError> {
    match existing {
        ExistingSession::Absent => Ok(RegistrationDecision::CreateNew),
        ExistingSession::Present {
            registered_at,
            last_seen_at,
            secret: Some(stored_secret),
        } => {
            if authorize_registration(
                input.caller_already_bound,
                stored_secret,
                input.provided_secret.as_ref(),
            ) {
                Ok(RegistrationDecision::RefreshExisting {
                    registered_at,
                    secret: stored_secret.clone(),
                })
            } else if is_session_reclaimable(
                input.has_active_listener,
                last_seen_at,
                input.now,
                input.session_ttl_seconds,
            ) {
                Ok(RegistrationDecision::ReclaimExpired)
            } else {
                Err(DomainError::UnauthorizedSession {
                    session_id: input.session_id.clone(),
                })
            }
        }
        ExistingSession::Present {
            registered_at,
            last_seen_at,
            secret: None,
        } => {
            if is_session_reclaimable(
                input.has_active_listener,
                last_seen_at,
                input.now,
                input.session_ttl_seconds,
            ) {
                Ok(RegistrationDecision::ReclaimExpired)
            } else {
                Ok(RegistrationDecision::RefreshExisting {
                    registered_at,
                    secret: input.generated_secret.clone(),
                })
            }
        }
    }
}

/// Resolves whether a `register` call creates a new session, refreshes an existing one,
/// reclaims an expired session with no active listener, or fails with
/// `DomainError::UnauthorizedSession`.
pub fn resolve_registration(
    existing: ExistingSession<'_>,
    input: &RegisterInput,
) -> Result<RegistrationResolution, DomainError> {
    match decide_registration(existing, input)? {
        RegistrationDecision::CreateNew | RegistrationDecision::ReclaimExpired => {
            Ok(RegistrationResolution {
                created: true,
                registered_at: input.now,
                session_secret: input.generated_secret.clone(),
            })
        }
        RegistrationDecision::RefreshExisting {
            registered_at,
            secret,
        } => Ok(RegistrationResolution {
            created: false,
            registered_at,
            session_secret: secret,
        }),
    }
}

/// Known interactive AI coding agent vendors plus custom labels.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClientVendor {
    Known(Harness),
    Other(String),
}

impl Serialize for ClientVendor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_label())
    }
}

impl<'de> Deserialize<'de> for ClientVendor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for ClientVendor {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("ClientVendor")
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "Client vendor label (e.g. \"antigravity\", \"claude-code\", \"codex\", \"opencode\", or a custom vendor label)."
        })
    }
}

impl ClientVendor {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidVendor {
                reason: "client vendor must not be empty".to_owned(),
            });
        }
        let vendor = match Harness::parse(trimmed) {
            Some(harness) => Self::Known(harness),
            None => Self::Other(trimmed.to_owned()),
        };
        Ok(vendor)
    }

    pub fn as_label(&self) -> &str {
        match self {
            Self::Known(harness) => harness.canonical_vendor_label(),
            Self::Other(label) => label.as_str(),
        }
    }

    /// Default value for `supports_claude_channel` when omitted during `register`.
    pub const fn default_supports_claude_channel(&self) -> bool {
        match self {
            Self::Known(harness) => harness.default_supports_claude_channel(),
            Self::Other(_) => false,
        }
    }
}

/// Registration mode controlling how a session handles inbound messages.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum RegisterMode {
    /// Register and stay continuously ready for inbound messages via the harness's best non-blocking mechanism.
    #[default]
    Listen,
    /// Register so peers can discover and message you; check messages explicitly when ready.
    OnDemand,
    /// Register to send messages without calling `wait_for_message`.
    SendOnly,
}

impl RegisterMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listen => "listen",
            Self::OnDemand => "on-demand",
            Self::SendOnly => "send-only",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw.trim() {
            "listen" => Ok(Self::Listen),
            "on-demand" => Ok(Self::OnDemand),
            "send-only" => Ok(Self::SendOnly),
            other => Err(DomainError::InvalidRegisterMode {
                value: other.to_owned(),
            }),
        }
    }
}

/// Liveness status of a message recipient at send time.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RecipientStatus {
    /// Recipient currently has an active `wait_for_message` listener or live Claude channel subscriber.
    Listening,
    /// Recipient was seen within `sessions.ttl_seconds` but has no active listener right now.
    Idle,
    /// Recipient's last heartbeat is older than `sessions.ttl_seconds` and has no active listener.
    Stale,
}

impl RecipientStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Idle => "idle",
            Self::Stale => "stale",
        }
    }

    /// Classifies a recipient's liveness at `now` given active listener/subscriber presence,
    /// its `last_seen_at` timestamp, and the configured session TTL in seconds.
    pub fn classify(
        has_active_listener: bool,
        last_seen_at: TimestampMs,
        now: TimestampMs,
        ttl_seconds: u64,
    ) -> Self {
        if has_active_listener {
            return Self::Listening;
        }
        let ttl_ms = i64::try_from(ttl_seconds.saturating_mul(1000)).unwrap_or(i64::MAX);
        let age_ms = now.as_i64().saturating_sub(last_seen_at.as_i64());
        if age_ms > ttl_ms {
            Self::Stale
        } else {
            Self::Idle
        }
    }
}

/// Delivery lifecycle for a queued peer message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Delivered,
    Revoked,
}

impl DeliveryState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "delivered" => Ok(Self::Delivered),
            "revoked" => Ok(Self::Revoked),
            other => Err(DomainError::InvalidDeliveryState {
                value: other.to_owned(),
            }),
        }
    }
}

/// Explicit delivery lifecycle state machine with its associated transition timestamp.
///
/// Impossible combinations (such as a message being both delivered and revoked, or delivered
/// without a timestamp) are unrepresentable by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeliveryStatus {
    Pending,
    Delivered { at: TimestampMs },
    Revoked { at: TimestampMs },
}

impl DeliveryStatus {
    pub const fn state(self) -> DeliveryState {
        match self {
            Self::Pending => DeliveryState::Pending,
            Self::Delivered { .. } => DeliveryState::Delivered,
            Self::Revoked { .. } => DeliveryState::Revoked,
        }
    }

    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    pub const fn delivered_at(self) -> Option<TimestampMs> {
        match self {
            Self::Delivered { at } => Some(at),
            Self::Pending | Self::Revoked { .. } => None,
        }
    }

    pub const fn revoked_at(self) -> Option<TimestampMs> {
        match self {
            Self::Revoked { at } => Some(at),
            Self::Pending | Self::Delivered { .. } => None,
        }
    }

    /// Transitions a pending message to `Delivered { at }`, rejecting terminal states.
    pub const fn deliver(self, at: TimestampMs) -> Result<Self, DeliveryState> {
        match self {
            Self::Pending => Ok(Self::Delivered { at }),
            Self::Delivered { .. } => Err(DeliveryState::Delivered),
            Self::Revoked { .. } => Err(DeliveryState::Revoked),
        }
    }

    /// Transitions a pending message to `Revoked { at }`, rejecting terminal states.
    pub const fn revoke(self, at: TimestampMs) -> Result<Self, DeliveryState> {
        match self {
            Self::Pending => Ok(Self::Revoked { at }),
            Self::Delivered { .. } => Err(DeliveryState::Delivered),
            Self::Revoked { .. } => Err(DeliveryState::Revoked),
        }
    }

    /// Reconstructs a validated [`DeliveryStatus`] from separate state and nullable timestamp columns.
    pub fn from_parts(
        state: DeliveryState,
        delivered_at: Option<TimestampMs>,
        revoked_at: Option<TimestampMs>,
    ) -> Result<Self, DomainError> {
        match (state, delivered_at, revoked_at) {
            (DeliveryState::Pending, None, None) => Ok(Self::Pending),
            (DeliveryState::Delivered, Some(at), None) => Ok(Self::Delivered { at }),
            (DeliveryState::Revoked, None, Some(at)) => Ok(Self::Revoked { at }),
            (state, delivered_at, revoked_at) => Err(DomainError::InvalidDeliveryState {
                value: format!(
                    "{} (delivered_at={:?}, revoked_at={:?})",
                    state.as_str(),
                    delivered_at.map(TimestampMs::as_i64),
                    revoked_at.map(TimestampMs::as_i64),
                ),
            }),
        }
    }

    /// Projects this status into its wire/SQLite `(state, delivered_at, revoked_at)` columns.
    pub const fn to_parts(self) -> (DeliveryState, Option<TimestampMs>, Option<TimestampMs>) {
        match self {
            Self::Pending => (DeliveryState::Pending, None, None),
            Self::Delivered { at } => (DeliveryState::Delivered, Some(at), None),
            Self::Revoked { at } => (DeliveryState::Revoked, None, Some(at)),
        }
    }
}

/// Registered agent session metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session_id: SessionId,
    pub vendor: ClientVendor,
    pub workspace: String,
    pub description: Option<String>,
    pub supports_claude_channel: bool,
    #[serde(default)]
    pub mode: RegisterMode,
    pub registered_at: TimestampMs,
    pub last_seen_at: TimestampMs,
}

/// Summary row returned by `list_sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSummary {
    pub session_id: SessionId,
    pub vendor: ClientVendor,
    pub workspace: String,
    pub description: Option<String>,
    pub supports_claude_channel: bool,
    #[serde(default)]
    pub mode: RegisterMode,
    pub registered_at: TimestampMs,
    pub last_seen_at: TimestampMs,
    pub unread_count: usize,
}

/// Durable peer-to-peer message record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRecord {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub body: String,
    pub metadata: BTreeMap<String, String>,
    pub status: DeliveryStatus,
    pub created_at: TimestampMs,
}

#[derive(Serialize)]
struct MessageRecordWireRef<'a> {
    id: MessageId,
    from_session: &'a SessionId,
    to_session: &'a SessionId,
    thread_id: &'a Option<String>,
    body: &'a str,
    metadata: &'a BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    delivered_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<TimestampMs>,
}

#[derive(Deserialize)]
struct MessageRecordWire {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    thread_id: Option<String>,
    body: String,
    metadata: BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    delivered_at: Option<TimestampMs>,
    #[serde(default)]
    revoked_at: Option<TimestampMs>,
}

impl Serialize for MessageRecord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, delivered_at, revoked_at) = self.status.to_parts();
        MessageRecordWireRef {
            id: self.id,
            from_session: &self.from_session,
            to_session: &self.to_session,
            thread_id: &self.thread_id,
            body: &self.body,
            metadata: &self.metadata,
            state,
            created_at: self.created_at,
            delivered_at,
            revoked_at,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MessageRecord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = MessageRecordWire::deserialize(deserializer)?;
        let status = DeliveryStatus::from_parts(wire.state, wire.delivered_at, wire.revoked_at)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            from_session: wire.from_session,
            to_session: wire.to_session,
            thread_id: wire.thread_id,
            body: wire.body,
            metadata: wire.metadata,
            status,
            created_at: wire.created_at,
        })
    }
}

/// Input to `register`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterInput {
    pub session_id: SessionId,
    pub vendor: ClientVendor,
    pub workspace: String,
    pub description: Option<String>,
    pub supports_claude_channel: bool,
    pub mode: RegisterMode,
    /// True when the calling MCP connection is already bound to `session_id`.
    pub caller_already_bound: bool,
    /// Optional secret provided by the caller when refreshing or re-binding an existing session.
    pub provided_secret: Option<SessionSecret>,
    /// Fresh secret generated by the shell for newly created or reclaimed sessions.
    pub generated_secret: SessionSecret,
    /// True when `session_id` currently has an active `wait_for_message` waiter or Claude channel subscriber.
    pub has_active_listener: bool,
    /// Configured session liveness TTL in seconds used to decide whether an expired session may be reclaimed.
    pub session_ttl_seconds: u64,
    pub now: TimestampMs,
}

/// Input to `send_message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendMessageInput {
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub body: String,
    pub metadata: BTreeMap<String, String>,
    pub now: TimestampMs,
}

/// Typed domain errors returned as values by pure core functions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainError {
    InvalidSessionId {
        reason: String,
    },
    InvalidSessionSecret {
        reason: String,
    },
    InvalidMessageId {
        value: i64,
    },
    InvalidTimestamp {
        value: i64,
    },
    InvalidVendor {
        reason: String,
    },
    InvalidDeliveryState {
        value: String,
    },
    InvalidRegisterMode {
        value: String,
    },
    EmptyWorkspace,
    NixStoreWorkspace {
        workspace: String,
    },
    EmptyMessageBody,
    MissingRecipientTarget,
    AmbiguousRecipientTarget,
    MissingMaxRecipients,
    InvalidRecipientBounds {
        min_recipients: usize,
        max_recipients: usize,
    },
    RecipientCountGuardFailed {
        matched_count: usize,
        min_recipients: usize,
        max_recipients: usize,
        matched_sessions: Vec<String>,
    },
    UnknownTargetSession {
        target: SessionId,
    },
    UnknownMessage {
        message_id: MessageId,
    },
    MessageNotRevocable {
        message_id: MessageId,
        state: DeliveryState,
    },
    UnauthorizedSession {
        session_id: SessionId,
    },
    SessionNotBound,
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSessionId { reason } => write!(f, "invalid session_id: {reason}"),
            Self::InvalidSessionSecret { reason } => write!(f, "invalid session_secret: {reason}"),
            Self::InvalidMessageId { value } => write!(f, "invalid message_id: {value}"),
            Self::InvalidTimestamp { value } => write!(f, "invalid timestamp_ms: {value}"),
            Self::InvalidVendor { reason } => write!(f, "invalid vendor: {reason}"),
            Self::InvalidDeliveryState { value } => {
                write!(f, "invalid delivery state: \"{value}\"")
            }
            Self::InvalidRegisterMode { value } => {
                write!(f, "invalid register mode: \"{value}\"")
            }
            Self::EmptyWorkspace => f.write_str("workspace must not be empty"),
            Self::NixStoreWorkspace { workspace } => write!(
                f,
                "workspace must be the repository checkout root directory, not a /nix/store path (got \"{workspace}\")"
            ),
            Self::EmptyMessageBody => f.write_str("message body must not be empty"),
            Self::MissingRecipientTarget => {
                f.write_str("must supply either `to_session` or `to_filter`")
            }
            Self::AmbiguousRecipientTarget => {
                f.write_str("supply either `to_session` or `to_filter`, not both")
            }
            Self::MissingMaxRecipients => f.write_str(
                "`max_recipients` is required when using `to_filter` to prevent unbounded broadcasts",
            ),
            Self::InvalidRecipientBounds {
                min_recipients,
                max_recipients,
            } => write!(
                f,
                "invalid recipient bounds: `min_recipients` ({min_recipients}) exceeds `max_recipients` ({max_recipients})"
            ),
            Self::RecipientCountGuardFailed {
                matched_count,
                min_recipients,
                max_recipients,
                matched_sessions,
            } => {
                let sessions_list = if matched_sessions.is_empty() {
                    "none".to_owned()
                } else {
                    matched_sessions
                        .iter()
                        .map(|id| format!("\"{id}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                if *matched_count > *max_recipients {
                    write!(
                        f,
                        "recipient count guard failed: matched {matched_count} sessions ({sessions_list}), which exceeds `max_recipients` ({max_recipients}); zero messages enqueued — tighten `to_filter` or raise `max_recipients`"
                    )
                } else {
                    write!(
                        f,
                        "recipient count guard failed: matched {matched_count} sessions ({sessions_list}), which is below `min_recipients` ({min_recipients}); zero messages enqueued — adjust `to_filter` or lower `min_recipients`"
                    )
                }
            }
            Self::UnknownTargetSession { target } => {
                write!(
                    f,
                    "target session \"{target}\" is not registered; call `list_sessions` to see active peers"
                )
            }
            Self::UnknownMessage { message_id } => {
                write!(f, "message {message_id} was not found")
            }
            Self::MessageNotRevocable { message_id, state } => {
                write!(
                    f,
                    "message {message_id} cannot be revoked because its state is \"{}\"",
                    state.as_str()
                )
            }
            Self::UnauthorizedSession { session_id } => {
                write!(
                    f,
                    "unauthorized access to session \"{session_id}\": connection is not bound to this session and session_secret did not match"
                )
            }
            Self::SessionNotBound => f.write_str(
                "MCP connection is not bound to a session; call `register` first or supply a valid `session_secret`",
            ),
        }
    }
}

impl std::error::Error for DomainError {}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn client_vendor_serializes_canonical_string_labels_and_parses_aliases() {
        let cases = [
            (ClientVendor::Known(Harness::Antigravity), "\"antigravity\""),
            (ClientVendor::Known(Harness::ClaudeCode), "\"claude-code\""),
            (ClientVendor::Known(Harness::Codex), "\"codex\""),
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
            TimestampMs::new(61_000).unwrap(),
            60,
        ));
        assert!(is_session_reclaimable(
            false,
            TimestampMs::new(1_000).unwrap(),
            TimestampMs::new(61_001).unwrap(),
            60,
        ));
        assert!(!is_session_reclaimable(
            true,
            TimestampMs::new(1_000).unwrap(),
            TimestampMs::new(10_000_000).unwrap(),
            60,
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
    fn message_record_wire_json_preserves_exact_schema_and_rejects_impossible_states() {
        let base = |status: DeliveryStatus| MessageRecord {
            id: MessageId::new(42).unwrap(),
            from_session: SessionId::parse("sender").unwrap(),
            to_session: SessionId::parse("receiver").unwrap(),
            thread_id: Some("topic".to_owned()),
            body: "hello".to_owned(),
            metadata: BTreeMap::from([("k".to_owned(), "v".to_owned())]),
            status,
            created_at: TimestampMs::new(1_000).unwrap(),
        };

        // Pending omits revoked_at and serializes delivered_at as null.
        let pending = base(DeliveryStatus::Pending);
        let pending_val = serde_json::to_value(&pending).unwrap();
        assert_eq!(pending_val["state"], "pending");
        assert!(pending_val.get("delivered_at").unwrap().is_null());
        assert!(pending_val.get("revoked_at").is_none());
        assert_eq!(
            serde_json::from_value::<MessageRecord>(pending_val).unwrap(),
            pending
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
        ];
        for bad in impossible_cases {
            assert!(
                serde_json::from_value::<MessageRecord>(bad.clone()).is_err(),
                "expected invalid MessageRecord JSON to fail: {bad}"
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
                                        DeliveryState::Pending => unreachable!(),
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
                                        DeliveryState::Pending => unreachable!(),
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
                        supports_claude_channel: false,
                        mode: RegisterMode::Listen,
                        caller_already_bound: op.caller_already_bound,
                        provided_secret,
                        generated_secret: generated_secret.clone(),
                        has_active_listener: op.has_active_listener,
                        session_ttl_seconds: op.ttl_seconds,
                        now,
                    };

                    let existing = match slot.as_ref() {
                        None => ExistingSession::Absent,
                        Some((registered_at, last_seen_at, secret)) => ExistingSession::Present {
                            registered_at: *registered_at,
                            last_seen_at: *last_seen_at,
                            secret: secret.as_ref(),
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
    }
}
