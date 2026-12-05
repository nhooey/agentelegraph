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
    InvalidMessageId { value: i64 },
    InvalidTimestamp { value: i64 },
    InvalidVendor { reason: String },
    InvalidDeliveryState { value: String },
    EmptyWorkspace,
    EmptyMessageBody,
    UnknownTargetSession { target: SessionId },
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSessionId { reason } => write!(f, "invalid session_id: {reason}"),
            Self::InvalidMessageId { value } => write!(f, "invalid message_id: {value}"),
            Self::InvalidTimestamp { value } => write!(f, "invalid timestamp_ms: {value}"),
            Self::InvalidVendor { reason } => write!(f, "invalid vendor: {reason}"),
            Self::InvalidDeliveryState { value } => {
                write!(f, "invalid delivery state: \"{value}\"")
            }
            Self::EmptyWorkspace => f.write_str("workspace must not be empty"),
            Self::EmptyMessageBody => f.write_str("message body must not be empty"),
            Self::UnknownTargetSession { target } => {
                write!(f, "target session \"{target}\" is not registered")
            }
        }
    }
}

impl std::error::Error for DomainError {}
