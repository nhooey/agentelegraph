//! Validated identifier, timestamp, workspace, and message-body newtypes.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::DomainError;

/// Milliseconds since the Unix epoch.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "i64")]
pub struct TimestampMs(i64);

impl TryFrom<i64> for TimestampMs {
    type Error = DomainError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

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
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String")]
pub struct SessionId(String);

impl TryFrom<String> for SessionId {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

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
#[serde(try_from = "String")]
pub struct SessionSecret(String);

impl TryFrom<String> for SessionSecret {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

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
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "i64")]
pub struct MessageId(i64);

impl TryFrom<i64> for MessageId {
    type Error = DomainError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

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

/// Validated non-empty sender-scoped idempotency key for deduplicating `send_message` retries.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String")]
pub struct IdempotencyKey(String);

impl TryFrom<String> for IdempotencyKey {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl IdempotencyKey {
    pub const MAX_LEN: usize = 128;

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidIdempotencyKey {
                reason: "idempotency_key must not be empty".to_owned(),
            });
        }
        if trimmed.len() > Self::MAX_LEN {
            return Err(DomainError::InvalidIdempotencyKey {
                reason: format!("idempotency_key exceeds {} bytes", Self::MAX_LEN),
            });
        }
        if trimmed.chars().any(char::is_control) {
            return Err(DomainError::InvalidIdempotencyKey {
                reason: "idempotency_key must not contain control characters".to_owned(),
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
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
    /// Maximum allowed UTF-8 byte length for a message body (256 KiB).
    pub const MAX_BYTES: usize = 256 * 1024;

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        if raw.trim().is_empty() {
            return Err(DomainError::EmptyMessageBody);
        }
        if raw.len() > Self::MAX_BYTES {
            return Err(DomainError::MessageBodyTooLarge {
                bytes: raw.len(),
                max_bytes: Self::MAX_BYTES,
            });
        }
        Ok(Self(raw.to_owned()))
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

/// Maximum number of key-value entries allowed in message `metadata`.
pub const MAX_MESSAGE_METADATA_ENTRIES: usize = 32;

/// Maximum allowed UTF-8 byte length for a message `metadata` key.
pub const MAX_MESSAGE_METADATA_KEY_BYTES: usize = 64;

/// Maximum allowed UTF-8 byte length for a message `metadata` value.
pub const MAX_MESSAGE_METADATA_VALUE_BYTES: usize = 1024;

/// Maximum combined UTF-8 byte length across all message `metadata` keys and values (16 KiB).
pub const MAX_MESSAGE_METADATA_TOTAL_BYTES: usize = 16 * 1024;

/// Reserved metadata key prefix used exclusively by broker-originated synthetic notifications.
pub const RESERVED_MESSAGE_METADATA_PREFIX: &str = "agentelegraph.";

/// Reserved envelope metadata keys populated by the broker on push channel notifications.
pub const RESERVED_MESSAGE_METADATA_KEYS: &[&str] = &[
    "from_session",
    "to_session",
    "message_id",
    "thread_id",
    "created_at_ms",
];

/// Validates user-supplied message `metadata`, enforcing size/character bounds and rejecting
/// broker-reserved prefixes (`agentelegraph.*`) and trusted envelope keys.
pub fn validate_user_message_metadata(raw: &BTreeMap<String, String>) -> Result<(), DomainError> {
    validate_message_metadata(raw)?;
    for key in raw.keys() {
        if key.starts_with(RESERVED_MESSAGE_METADATA_PREFIX) {
            return Err(DomainError::InvalidMessageMetadata {
                reason: format!(
                    "message metadata key \"{key}\" uses reserved prefix \"{RESERVED_MESSAGE_METADATA_PREFIX}\""
                ),
            });
        }
        if RESERVED_MESSAGE_METADATA_KEYS.contains(&key.as_str()) {
            return Err(DomainError::InvalidMessageMetadata {
                reason: format!(
                    "message metadata key \"{key}\" is reserved for message envelope fields"
                ),
            });
        }
    }
    Ok(())
}

/// Validates message `metadata` entry count, key/value byte sizes, and total byte size.
pub fn validate_message_metadata(raw: &BTreeMap<String, String>) -> Result<(), DomainError> {
    if raw.len() > MAX_MESSAGE_METADATA_ENTRIES {
        return Err(DomainError::InvalidMessageMetadata {
            reason: format!(
                "message metadata has {} entries, exceeding maximum of {MAX_MESSAGE_METADATA_ENTRIES}",
                raw.len()
            ),
        });
    }
    let mut total_bytes: usize = 0;
    for (key, value) in raw {
        let trimmed_key = key.trim();
        if trimmed_key.is_empty() {
            return Err(DomainError::InvalidMessageMetadata {
                reason: "message metadata key must not be empty".to_owned(),
            });
        }
        if trimmed_key != key {
            return Err(DomainError::InvalidMessageMetadata {
                reason: format!(
                    "message metadata key \"{trimmed_key}\" must not have leading or trailing whitespace"
                ),
            });
        }
        if key.chars().any(char::is_control) {
            return Err(DomainError::InvalidMessageMetadata {
                reason: "message metadata key must not contain control characters".to_owned(),
            });
        }
        if key.len() > MAX_MESSAGE_METADATA_KEY_BYTES {
            return Err(DomainError::InvalidMessageMetadata {
                reason: format!(
                    "message metadata key \"{key}\" exceeds {MAX_MESSAGE_METADATA_KEY_BYTES} bytes"
                ),
            });
        }
        if value.len() > MAX_MESSAGE_METADATA_VALUE_BYTES {
            return Err(DomainError::InvalidMessageMetadata {
                reason: format!(
                    "message metadata value for key \"{key}\" exceeds {MAX_MESSAGE_METADATA_VALUE_BYTES} bytes"
                ),
            });
        }
        total_bytes = total_bytes
            .saturating_add(key.len())
            .saturating_add(value.len());
        if total_bytes > MAX_MESSAGE_METADATA_TOTAL_BYTES {
            return Err(DomainError::InvalidMessageMetadata {
                reason: format!(
                    "message metadata exceeds maximum combined size of {MAX_MESSAGE_METADATA_TOTAL_BYTES} bytes"
                ),
            });
        }
    }
    Ok(())
}
