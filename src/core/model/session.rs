//! Session metadata, registration modes, liveness classification, and registration decisions.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::core::harness::Harness;

use super::DomainError;
use super::delivery::BROKER_SYSTEM_SESSION_ID;
use super::ids::{SessionId, SessionSecret, TimestampMs};

/// Validates a local session identifier against broker-reserved names and, when federation is
/// enabled, the `@`-free local namespace invariant.
///
/// In single-host mode (`federation_enabled == false`), legacy `@` characters remain allowed for
/// backward compatibility. When federation is enabled, bare names stay unambiguously local while
/// `session@node` denotes a remote peer address.
///
/// # Errors
///
/// Returns [`DomainError::InvalidSessionId`] when `session_id` equals `_broker` or contains `'@'`
/// while federation is enabled.
pub fn validate_local_session_id(
    session_id: &SessionId,
    federation_enabled: bool,
) -> Result<(), DomainError> {
    if session_id.as_str() == BROKER_SYSTEM_SESSION_ID {
        return Err(DomainError::InvalidSessionId {
            reason: format!(
                "session ID \"{BROKER_SYSTEM_SESSION_ID}\" is reserved for broker system notifications"
            ),
        });
    }
    if federation_enabled && session_id.as_str().contains('@') {
        return Err(DomainError::InvalidSessionId {
            reason: "local session ID must not contain '@' when federation is enabled (use bare names locally; 'session@node' addresses remote peers)".to_owned(),
        });
    }
    Ok(())
}

/// Maximum allowed UTF-8 byte length for a normalized `conversation_id`.
pub const MAX_CONVERSATION_ID_BYTES: usize = 256;

/// Maximum number of key-value entries allowed in session `metadata`.
pub const MAX_SESSION_METADATA_ENTRIES: usize = 16;

/// Maximum allowed UTF-8 byte length for a session `metadata` key.
pub const MAX_SESSION_METADATA_KEY_BYTES: usize = 64;

/// Maximum allowed UTF-8 byte length for a session `metadata` value.
pub const MAX_SESSION_METADATA_VALUE_BYTES: usize = 512;

/// Normalizes and validates an optional harness `conversation_id`.
///
/// Leading and trailing whitespace is trimmed and empty/whitespace-only strings collapse to
/// `Ok(None)`. Rejects values containing control characters or exceeding
/// [`MAX_CONVERSATION_ID_BYTES`] UTF-8 bytes.
pub fn validate_conversation_id(raw: Option<&str>) -> Result<Option<String>, DomainError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_CONVERSATION_ID_BYTES {
        return Err(DomainError::InvalidConversationId {
            reason: format!("conversation_id exceeds {MAX_CONVERSATION_ID_BYTES} bytes"),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(DomainError::InvalidConversationId {
            reason: "conversation_id must not contain control characters".to_owned(),
        });
    }
    Ok(Some(trimmed.to_owned()))
}

/// Normalizes a candidate session `metadata` value, returning `None` when absent,
/// blank, containing control characters, or exceeding [`MAX_SESSION_METADATA_VALUE_BYTES`].
#[must_use]
pub fn normalize_safe_metadata_value(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|value| !value.is_empty())?;
    if trimmed.len() > MAX_SESSION_METADATA_VALUE_BYTES || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Validates session `metadata` bounds before persistence.
///
/// Rejects maps with more than [`MAX_SESSION_METADATA_ENTRIES`] entries, blank keys, keys with
/// leading or trailing whitespace, keys or values containing control characters, keys exceeding
/// [`MAX_SESSION_METADATA_KEY_BYTES`] UTF-8 bytes, or values exceeding
/// [`MAX_SESSION_METADATA_VALUE_BYTES`] UTF-8 bytes.
pub fn validate_session_metadata(
    raw: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, DomainError> {
    if raw.len() > MAX_SESSION_METADATA_ENTRIES {
        return Err(DomainError::InvalidSessionMetadata {
            reason: format!(
                "session metadata has {} entries, exceeding maximum of {MAX_SESSION_METADATA_ENTRIES}",
                raw.len()
            ),
        });
    }
    for (key, value) in raw {
        let trimmed_key = key.trim();
        if trimmed_key.is_empty() {
            return Err(DomainError::InvalidSessionMetadata {
                reason: "session metadata key must not be empty".to_owned(),
            });
        }
        if trimmed_key != key {
            return Err(DomainError::InvalidSessionMetadata {
                reason: format!(
                    "session metadata key \"{trimmed_key}\" must not have leading or trailing whitespace"
                ),
            });
        }
        if key.chars().any(char::is_control) {
            return Err(DomainError::InvalidSessionMetadata {
                reason: "session metadata key must not contain control characters".to_owned(),
            });
        }
        if key.len() > MAX_SESSION_METADATA_KEY_BYTES {
            return Err(DomainError::InvalidSessionMetadata {
                reason: format!(
                    "session metadata key \"{key}\" exceeds {MAX_SESSION_METADATA_KEY_BYTES} bytes"
                ),
            });
        }
        if value.len() > MAX_SESSION_METADATA_VALUE_BYTES {
            return Err(DomainError::InvalidSessionMetadata {
                reason: format!(
                    "session metadata value for key \"{key}\" exceeds {MAX_SESSION_METADATA_VALUE_BYTES} bytes"
                ),
            });
        }
        if value.chars().any(char::is_control) {
            return Err(DomainError::InvalidSessionMetadata {
                reason: format!(
                    "session metadata value for key \"{key}\" must not contain control characters"
                ),
            });
        }
    }
    Ok(raw.clone())
}

/// Resolves persisted `(conversation_id, metadata)` during `register`.
///
/// - On new creation or expired/exited reclamation (`created == true`), incoming validated values
///   strictly replace any prior state.
/// - On authorized refresh or takeover (`created == false`), a supplied `conversation_id` replaces
///   the stored value while `None` preserves it, and supplied `metadata` keys merge on top of
///   stored keys (preserving stored keys when empty) while enforcing [`MAX_SESSION_METADATA_ENTRIES`].
pub fn resolve_session_attributes(
    created: bool,
    existing_conversation_id: Option<&str>,
    existing_metadata: Option<&BTreeMap<String, String>>,
    incoming_conversation_id: Option<String>,
    incoming_metadata: BTreeMap<String, String>,
) -> Result<(Option<String>, BTreeMap<String, String>), DomainError> {
    if created {
        return Ok((incoming_conversation_id, incoming_metadata));
    }
    let conversation_id =
        incoming_conversation_id.or_else(|| existing_conversation_id.map(ToOwned::to_owned));
    let metadata = match existing_metadata {
        Some(existing) if !existing.is_empty() => {
            if incoming_metadata.is_empty() {
                existing.clone()
            } else {
                let merged: BTreeMap<String, String> = existing
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .chain(incoming_metadata)
                    .collect();
                validate_session_metadata(&merged)?
            }
        }
        _ => incoming_metadata,
    };
    Ok((conversation_id, metadata))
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

/// Initial ownership epoch assigned to a newly created session.
pub const DEFAULT_SESSION_EPOCH: u64 = 1;

const fn default_session_epoch() -> u64 {
    DEFAULT_SESSION_EPOCH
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
        session_epoch: u64,
    },
}

/// Pre-provisioned permanent identity policy enforced during `register`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticIdentityPolicy {
    /// Pre-provisioned secret required for every registration of this session ID.
    pub secret: SessionSecret,
    /// When `true`, presenting `secret` immediately supersedes an active session or listener.
    pub allow_takeover: bool,
    /// When `true`, cold-start seeding inserts a dormant row at epoch `0` so the identity's
    /// first real registration advances cleanly to `DEFAULT_SESSION_EPOCH` (`1`).
    pub dormant_seed: bool,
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
    pub session_epoch: u64,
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
            session_epoch: _,
        } => {
            if input.caller_already_bound {
                Ok(RegistrationDecision::RefreshExisting {
                    registered_at,
                    secret: policy.secret.clone(),
                })
            } else if policy.allow_takeover
                || is_session_reclaimable(
                    input.has_active_listener,
                    last_seen_at,
                    exited_at,
                    input.now,
                    input.session_ttl_seconds,
                )
            {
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
            session_epoch: _,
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
            session_epoch: _,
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
    let prior_epoch = match existing {
        ExistingSession::Absent => 0,
        ExistingSession::Present { session_epoch, .. } => session_epoch,
    };
    let is_dormant_seed = input
        .static_identity
        .as_ref()
        .is_some_and(|policy| policy.dormant_seed);
    match decide_registration(existing, input)? {
        RegistrationDecision::CreateNew => Ok(RegistrationResolution {
            created: true,
            registered_at: input.now,
            session_secret: initial_secret,
            session_epoch: if is_dormant_seed {
                0
            } else {
                DEFAULT_SESSION_EPOCH
            },
            superseded_existing: false,
        }),
        RegistrationDecision::ReclaimExpired => Ok(RegistrationResolution {
            created: true,
            registered_at: input.now,
            session_secret: initial_secret,
            session_epoch: prior_epoch.max(DEFAULT_SESSION_EPOCH).saturating_add(1),
            superseded_existing: false,
        }),
        RegistrationDecision::RefreshExisting {
            registered_at,
            secret,
        } => Ok(RegistrationResolution {
            created: false,
            registered_at,
            session_secret: secret,
            session_epoch: prior_epoch.max(DEFAULT_SESSION_EPOCH),
            superseded_existing: false,
        }),
        RegistrationDecision::TakeoverExisting {
            registered_at,
            secret,
        } => Ok(RegistrationResolution {
            created: false,
            registered_at,
            session_secret: secret,
            session_epoch: prior_epoch.saturating_add(1),
            superseded_existing: prior_epoch > 0,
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
            "description": "Client vendor label (e.g. \"antigravity\", \"claude-code\", \"codex\", \"grok\", \"opencode\", or a custom vendor label)."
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

    /// Parses a canonical recipient status label (`"listening"`, `"idle"`, or `"stale"`).
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw.trim() {
            "listening" => Ok(Self::Listening),
            "idle" => Ok(Self::Idle),
            "stale" => Ok(Self::Stale),
            other => Err(DomainError::InvalidRecipientStatus {
                value: other.to_owned(),
            }),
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    pub supports_claude_channel: bool,
    #[serde(default)]
    pub mode: RegisterMode,
    pub registered_at: TimestampMs,
    pub last_seen_at: TimestampMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited_at: Option<TimestampMs>,
    #[serde(default = "default_session_epoch")]
    pub session_epoch: u64,
}

impl SessionRecord {
    /// Returns the `(SessionId, session_epoch)` ownership token for binding an MCP connection.
    #[must_use]
    pub fn binding(&self) -> (SessionId, u64) {
        (self.session_id.clone(), self.session_epoch)
    }
}

/// Summary row returned by `list_sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSummary {
    pub session_id: SessionId,
    pub vendor: ClientVendor,
    pub workspace: String,
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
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
    pub conversation_id: Option<String>,
    pub metadata: BTreeMap<String, String>,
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
