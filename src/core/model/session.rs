//! Session metadata, registration modes, liveness classification, and registration decisions.

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::core::harness::Harness;

use super::DomainError;
use super::ids::{SessionId, SessionSecret, TimestampMs};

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

/// Returns `true` when an existing session has no active waiter or channel subscriber
/// and is either cleanly exited or expired (past `ttl_seconds` since `last_seen_at`),
/// allowing immediate reclamation by a fresh registration.
pub fn is_session_reclaimable(
    has_active_listener: bool,
    last_seen_at: TimestampMs,
    exited_at: Option<TimestampMs>,
    now: TimestampMs,
    ttl_seconds: u64,
) -> bool {
    if has_active_listener {
        return false;
    }
    exited_at.is_some()
        || RecipientStatus::classify(false, last_seen_at, now, ttl_seconds)
            == RecipientStatus::Stale
}

/// Existing persisted session state consulted during `register`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingSession<'a> {
    Absent,
    Present {
        registered_at: TimestampMs,
        last_seen_at: TimestampMs,
        exited_at: Option<TimestampMs>,
        secret: Option<&'a SessionSecret>,
    },
}

/// Pre-provisioned permanent identity policy enforced during `register`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticIdentityPolicy {
    /// Pre-provisioned secret required for every registration of this session ID.
    pub secret: SessionSecret,
    /// When `true`, presenting `secret` immediately supersedes an active session or listener.
    pub allow_takeover: bool,
}

/// Pure decision produced when validating a `register` request against existing state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationDecision {
    CreateNew,
    RefreshExisting {
        registered_at: TimestampMs,
        secret: SessionSecret,
    },
    TakeoverExisting {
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
    pub superseded_existing: bool,
}

/// Decides whether a `register` call creates a new session, refreshes an existing one,
/// takes over an active permanent identity, reclaims an expired session with no active
/// listener, or fails with `DomainError::UnauthorizedSession`.
pub fn decide_registration(
    existing: ExistingSession<'_>,
    input: &RegisterInput,
) -> Result<RegistrationDecision, DomainError> {
    match input.static_identity.as_ref() {
        Some(policy) => decide_static_registration(existing, input, policy),
        None => decide_dynamic_registration(existing, input),
    }
}

fn decide_static_registration(
    existing: ExistingSession<'_>,
    input: &RegisterInput,
    policy: &StaticIdentityPolicy,
) -> Result<RegistrationDecision, DomainError> {
    let secret_matches = input
        .provided_secret
        .as_ref()
        .is_some_and(|provided| policy.secret.constant_time_eq(provided));
    if !secret_matches {
        return Err(DomainError::UnauthorizedSession {
            session_id: input.session_id.clone(),
        });
    }

    match existing {
        ExistingSession::Absent => Ok(RegistrationDecision::CreateNew),
        ExistingSession::Present {
            registered_at,
            last_seen_at,
            exited_at,
            secret: _,
        } => {
            if input.caller_already_bound
                || is_session_reclaimable(
                    input.has_active_listener,
                    last_seen_at,
                    exited_at,
                    input.now,
                    input.session_ttl_seconds,
                )
            {
                Ok(RegistrationDecision::RefreshExisting {
                    registered_at,
                    secret: policy.secret.clone(),
                })
            } else if policy.allow_takeover {
                Ok(RegistrationDecision::TakeoverExisting {
                    registered_at,
                    secret: policy.secret.clone(),
                })
            } else {
                Err(DomainError::UnauthorizedSession {
                    session_id: input.session_id.clone(),
                })
            }
        }
    }
}

fn decide_dynamic_registration(
    existing: ExistingSession<'_>,
    input: &RegisterInput,
) -> Result<RegistrationDecision, DomainError> {
    match existing {
        ExistingSession::Absent => Ok(RegistrationDecision::CreateNew),
        ExistingSession::Present {
            registered_at,
            last_seen_at,
            exited_at,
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
                exited_at,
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
            exited_at,
            secret: None,
        } => {
            if is_session_reclaimable(
                input.has_active_listener,
                last_seen_at,
                exited_at,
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
/// takes over an active permanent identity, reclaims an expired session with no active
/// listener, or fails with `DomainError::UnauthorizedSession`.
pub fn resolve_registration(
    existing: ExistingSession<'_>,
    input: &RegisterInput,
) -> Result<RegistrationResolution, DomainError> {
    let initial_secret = input.static_identity.as_ref().map_or_else(
        || input.generated_secret.clone(),
        |policy| policy.secret.clone(),
    );
    match decide_registration(existing, input)? {
        RegistrationDecision::CreateNew | RegistrationDecision::ReclaimExpired => {
            Ok(RegistrationResolution {
                created: true,
                registered_at: input.now,
                session_secret: initial_secret,
                superseded_existing: false,
            })
        }
        RegistrationDecision::RefreshExisting {
            registered_at,
            secret,
        } => Ok(RegistrationResolution {
            created: false,
            registered_at,
            session_secret: secret,
            superseded_existing: false,
        }),
        RegistrationDecision::TakeoverExisting {
            registered_at,
            secret,
        } => Ok(RegistrationResolution {
            created: false,
            registered_at,
            session_secret: secret,
            superseded_existing: true,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited_at: Option<TimestampMs>,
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
    /// Optional pre-provisioned permanent identity policy configured under `sessions.identities`.
    pub static_identity: Option<StaticIdentityPolicy>,
    pub now: TimestampMs,
}
