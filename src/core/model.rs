use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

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

/// Known interactive AI coding agent vendors plus custom labels.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClientVendor {
    Antigravity,
    ClaudeCode,
    Codex,
    OpenCode,
    Other(String),
}

impl ClientVendor {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidVendor {
                reason: "client vendor must not be empty".to_owned(),
            });
        }
        let normalized = trimmed.to_ascii_lowercase();
        let vendor = match normalized.as_str() {
            "antigravity" | "antigravity-cli" | "agy" => Self::Antigravity,
            "claude" | "claude-code" | "claudecode" => Self::ClaudeCode,
            "codex" | "codex-cli" => Self::Codex,
            "opencode" | "open-code" => Self::OpenCode,
            _ => Self::Other(trimmed.to_owned()),
        };
        Ok(vendor)
    }

    pub fn as_label(&self) -> &str {
        match self {
            Self::Antigravity => "antigravity",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Other(label) => label.as_str(),
        }
    }
}

/// Delivery lifecycle for a queued peer message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Delivered,
}

impl DeliveryState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "delivered" => Ok(Self::Delivered),
            other => Err(DomainError::InvalidDeliveryState {
                value: other.to_owned(),
            }),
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
    pub registered_at: TimestampMs,
    pub last_seen_at: TimestampMs,
    pub unread_count: usize,
}

/// Durable peer-to-peer message record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub body: String,
    pub metadata: BTreeMap<String, String>,
    pub state: DeliveryState,
    pub created_at: TimestampMs,
    pub delivered_at: Option<TimestampMs>,
}

/// Input to `register`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterInput {
    pub session_id: SessionId,
    pub vendor: ClientVendor,
    pub workspace: String,
    pub description: Option<String>,
    pub supports_claude_channel: bool,
    /// True when the calling MCP connection is already bound to `session_id`.
    pub caller_already_bound: bool,
    /// Optional secret provided by the caller when refreshing or re-binding an existing session.
    pub provided_secret: Option<SessionSecret>,
    /// Fresh secret generated by the shell for newly created sessions.
    pub generated_secret: SessionSecret,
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
    InvalidSessionId { reason: String },
    InvalidSessionSecret { reason: String },
    InvalidMessageId { value: i64 },
    InvalidTimestamp { value: i64 },
    InvalidVendor { reason: String },
    InvalidDeliveryState { value: String },
    EmptyWorkspace,
    EmptyMessageBody,
    UnknownTargetSession { target: SessionId },
    UnauthorizedSession { session_id: SessionId },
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
            Self::EmptyWorkspace => f.write_str("workspace must not be empty"),
            Self::EmptyMessageBody => f.write_str("message body must not be empty"),
            Self::UnknownTargetSession { target } => {
                write!(
                    f,
                    "target session \"{target}\" is not registered; call `list_sessions` to see active peers"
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
