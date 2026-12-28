//! Validated identifier, timestamp, workspace, and message-body newtypes.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::{Builder, NoContext, Timestamp, Uuid, Variant, Version};

use super::DomainError;
use super::delivery::BROKER_SYSTEM_SESSION_ID;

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

    pub fn saturating_add_ms(self, ms: u64) -> Self {
        let delta = i64::try_from(ms).unwrap_or(i64::MAX);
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

/// Validated DNS-label-compatible lowercase ASCII identifier for a federated daemon node.
///
/// Enforces `1..=63` ASCII bytes starting and ending with `[a-z0-9]` with optional internal `-`,
/// forbidding `@`, `*`, `?`, uppercase, whitespace, control characters, and reserved `_broker`.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String")]
pub struct NodeId(String);

impl TryFrom<String> for NodeId {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl FromStr for NodeId {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl From<NodeId> for String {
    fn from(id: NodeId) -> Self {
        id.0
    }
}

impl AsRef<str> for NodeId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl NodeId {
    /// Maximum byte length of a DNS-label-compatible node identifier.
    pub const MAX_LEN: usize = 63;

    /// Parses and validates a lowercase ASCII DNS-label node identifier.
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidNodeId`] when `raw` is empty, equals `_broker`, exceeds
    /// [`Self::MAX_LEN`] bytes, contains whitespace, control characters, uppercase letters, or
    /// punctuation outside `-`, or begins/ends with `-`.
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        if raw.is_empty() {
            return Err(DomainError::InvalidNodeId {
                reason: "node_id must not be empty".to_owned(),
            });
        }
        if raw == BROKER_SYSTEM_SESSION_ID {
            return Err(DomainError::InvalidNodeId {
                reason: format!("node_id \"{BROKER_SYSTEM_SESSION_ID}\" is reserved"),
            });
        }
        if raw.len() > Self::MAX_LEN {
            return Err(DomainError::InvalidNodeId {
                reason: format!("node_id exceeds {} bytes", Self::MAX_LEN),
            });
        }
        if raw.chars().any(char::is_control) {
            return Err(DomainError::InvalidNodeId {
                reason: "node_id must not contain control characters".to_owned(),
            });
        }
        if raw.chars().any(char::is_whitespace) {
            return Err(DomainError::InvalidNodeId {
                reason: "node_id must not contain whitespace".to_owned(),
            });
        }
        if !raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(DomainError::InvalidNodeId {
                reason:
                    "node_id must contain only lowercase ASCII letters, digits, and hyphens [a-z0-9-]"
                        .to_owned(),
            });
        }
        let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        let bytes = raw.as_bytes();
        if !bytes.first().copied().is_some_and(is_alnum)
            || !bytes.last().copied().is_some_and(is_alnum)
        {
            return Err(DomainError::InvalidNodeId {
                reason:
                    "node_id must start and end with [a-z0-9] (leading/trailing '-' is invalid)"
                        .to_owned(),
            });
        }
        Ok(Self(raw.to_owned()))
    }

    /// Returns the validated node identifier string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes this identifier and returns the inner `String`.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Algebraic peer session address distinguishing bare local sessions (`session`) from
/// host-qualified remote sessions (`session@node`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PeerAddress {
    Local(SessionId),
    Remote { session: SessionId, node: NodeId },
}

impl PeerAddress {
    /// Parses `session` as [`Self::Local`] or `session@node` as [`Self::Remote`].
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidPeerAddress`] when `raw` is empty, contains control
    /// characters, contains multiple `@` separators, has whitespace immediately before `@`, or
    /// omits the session or node portion. Returns [`DomainError::InvalidSessionId`] or
    /// [`DomainError::InvalidNodeId`] when the session or node component fails validation.
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidPeerAddress {
                reason: "peer address must not be empty".to_owned(),
            });
        }
        if raw.chars().any(char::is_control) {
            return Err(DomainError::InvalidPeerAddress {
                reason: "peer address must not contain control characters".to_owned(),
            });
        }
        match trimmed.split_once('@') {
            None => Ok(Self::Local(SessionId::parse(trimmed)?)),
            Some((session_part, node_part)) => {
                if node_part.contains('@') {
                    return Err(DomainError::InvalidPeerAddress {
                        reason: "peer address must contain at most one '@'".to_owned(),
                    });
                }
                if session_part.is_empty() {
                    return Err(DomainError::InvalidPeerAddress {
                        reason: "peer address session before '@' must not be empty".to_owned(),
                    });
                }
                if session_part.trim() != session_part {
                    return Err(DomainError::InvalidPeerAddress {
                        reason: "peer address session must not have whitespace before '@'"
                            .to_owned(),
                    });
                }
                if node_part.is_empty() {
                    return Err(DomainError::InvalidPeerAddress {
                        reason: "peer address node after '@' must not be empty".to_owned(),
                    });
                }
                let session = SessionId::parse(session_part)?;
                let node = NodeId::parse(node_part)?;
                Ok(Self::Remote { session, node })
            }
        }
    }

    /// Returns the target session identifier regardless of locality.
    #[must_use]
    pub const fn session(&self) -> &SessionId {
        match self {
            Self::Local(session) | Self::Remote { session, .. } => session,
        }
    }

    /// Returns the remote [`NodeId`] when this address is host-qualified, or `None` for local.
    #[must_use]
    pub const fn node(&self) -> Option<&NodeId> {
        match self {
            Self::Local(_) => None,
            Self::Remote { node, .. } => Some(node),
        }
    }

    /// Returns `true` when this address targets a local session.
    #[must_use]
    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local(_))
    }

    /// Returns `true` when this address targets a remote node.
    #[must_use]
    pub const fn is_remote(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    /// Normalizes `session@<local_node>` to [`Self::Local`], leaving bare local addresses and
    /// other remote nodes unchanged.
    #[must_use]
    pub fn normalize_for_local_node(self, local_node: Option<&NodeId>) -> Self {
        match self {
            Self::Remote { session, node } if local_node == Some(&node) => Self::Local(session),
            Self::Local(session) => Self::Local(session),
            Self::Remote { session, node } => Self::Remote { session, node },
        }
    }

    /// Formats and validates the canonical host-qualified `"<session>@<node>"` [`SessionId`],
    /// rejecting bare `session` values that already contain `'@'` or combined IDs exceeding
    /// [`SessionId::MAX_LEN`].
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidSessionId`] when `session` contains `'@'` or the combined
    /// `"<session>@<node>"` fails [`SessionId::parse`].
    pub fn qualified_session_id(
        session: &SessionId,
        node: &NodeId,
    ) -> Result<SessionId, DomainError> {
        if session.as_str().contains('@') {
            return Err(DomainError::InvalidSessionId {
                reason: "bare session ID must not contain '@' before host qualification".to_owned(),
            });
        }
        SessionId::parse(&format!("{session}@{node}"))
    }
}

impl fmt::Display for PeerAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(session) => f.write_str(session.as_str()),
            Self::Remote { session, node } => {
                write!(f, "{}@{}", session.as_str(), node.as_str())
            }
        }
    }
}

impl TryFrom<String> for PeerAddress {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl FromStr for PeerAddress {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for PeerAddress {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for PeerAddress {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for PeerAddress {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("PeerAddress")
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "Peer session address formatted as \"session\" for a local session or \"session@node\" for a remote session."
        })
    }
}

/// Validated globally unique federation envelope identifier backed by an RFC 9562 UUID.
///
/// Newly generated envelope IDs use time-ordered UUIDv7 derived from an explicit [`TimestampMs`]
/// (never reading the wall clock directly inside pure core code) and store their canonical
/// lowercase hyphenated 36-byte string representation alongside the parsed UUID bytes.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EnvelopeId {
    uuid: Uuid,
    canonical: String,
}

impl EnvelopeId {
    /// Maximum Unix millisecond timestamp representable in a 48-bit RFC 9562 UUIDv7 (`2^48 - 1`).
    pub const MAX_TIMESTAMP_MS: i64 = (1_i64 << 48) - 1;

    /// Parses a canonical 36-character hyphenated RFC 9562 UUID string, normalizing to lowercase.
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidEnvelopeId`] when `raw` is not a 36-character hyphenated
    /// UUID or is the nil UUID (`00000000-0000-0000-0000-000000000000`).
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        if raw.len() != 36 {
            return Err(DomainError::InvalidEnvelopeId {
                reason: "envelope_id must be a canonical 36-character hyphenated UUID".to_owned(),
            });
        }
        let uuid = Uuid::parse_str(raw).map_err(|err| DomainError::InvalidEnvelopeId {
            reason: format!("invalid UUID: {err}"),
        })?;
        if uuid.is_nil() {
            return Err(DomainError::InvalidEnvelopeId {
                reason: "envelope_id must not be the nil UUID".to_owned(),
            });
        }
        Ok(Self::from_uuid(uuid))
    }

    /// Generates an RFC 9562 UUIDv7 at the caller-supplied `timestamp` using CSPRNG entropy for
    /// the 74 random payload bits.
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidEnvelopeId`] when `timestamp` exceeds
    /// [`Self::MAX_TIMESTAMP_MS`].
    pub fn generate_at(timestamp: TimestampMs) -> Result<Self, DomainError> {
        let millis = Self::validated_v7_millis(timestamp)?;
        let secs = millis / 1_000;
        let subsec_nanos = u32::try_from((millis % 1_000) * 1_000_000).map_err(|_| {
            DomainError::InvalidEnvelopeId {
                reason: "sub-second nanoseconds out of range".to_owned(),
            }
        })?;
        let uuid = Uuid::new_v7(Timestamp::from_unix(NoContext, secs, subsec_nanos));
        Ok(Self::from_uuid(uuid))
    }

    /// Deterministically constructs an RFC 9562 UUIDv7 from `timestamp` and 10 caller-supplied
    /// payload bytes (version and variant bits are set per RFC 9562 Section 5.7).
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidEnvelopeId`] when `timestamp` exceeds
    /// [`Self::MAX_TIMESTAMP_MS`].
    pub fn from_timestamp_and_random(
        timestamp: TimestampMs,
        random_bytes: [u8; 10],
    ) -> Result<Self, DomainError> {
        let millis = Self::validated_v7_millis(timestamp)?;
        let uuid = Builder::from_unix_timestamp_millis(millis, &random_bytes).into_uuid();
        Ok(Self::from_uuid(uuid))
    }

    /// Deterministically constructs an RFC 9562 UUIDv7 from `timestamp` and a monotonic `counter`,
    /// preserving strict lexicographical order across `(timestamp, counter)` pairs for unit and
    /// property tests.
    ///
    /// # Errors
    ///
    /// Returns [`DomainError::InvalidEnvelopeId`] when `timestamp` exceeds
    /// [`Self::MAX_TIMESTAMP_MS`].
    pub fn from_timestamp_and_counter(
        timestamp: TimestampMs,
        counter: u64,
    ) -> Result<Self, DomainError> {
        let low_62 = (counter & 0x3FFF_FFFF_FFFF_FFFF).to_be_bytes();
        let top_2 = u8::try_from(counter >> 62).unwrap_or(0);
        let payload = [
            0, top_2, low_62[0], low_62[1], low_62[2], low_62[3], low_62[4], low_62[5], low_62[6],
            low_62[7],
        ];
        Self::from_timestamp_and_random(timestamp, payload)
    }

    /// Returns the canonical lowercase hyphenated UUID string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    /// Returns the underlying 16-byte big-endian UUID representation.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        self.uuid.as_bytes()
    }

    /// Returns `true` when this envelope ID is an RFC 9562 version 7 UUID.
    #[must_use]
    pub fn is_v7(&self) -> bool {
        self.uuid.get_version() == Some(Version::SortRand)
            && self.uuid.get_variant() == Variant::RFC4122
    }

    /// Extracts the embedded 48-bit Unix millisecond timestamp when this envelope ID is a UUIDv7.
    #[must_use]
    pub fn timestamp_ms(&self) -> Option<TimestampMs> {
        if !self.is_v7() {
            return None;
        }
        let (secs, subsec_nanos) = self.uuid.get_timestamp()?.to_unix();
        let millis = secs
            .checked_mul(1_000)?
            .checked_add(u64::from(subsec_nanos / 1_000_000))?;
        i64::try_from(millis)
            .ok()
            .and_then(|ms| TimestampMs::new(ms).ok())
    }

    /// Consumes this identifier and returns the canonical lowercase hyphenated UUID `String`.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.canonical
    }

    fn validated_v7_millis(timestamp: TimestampMs) -> Result<u64, DomainError> {
        let raw = timestamp.as_i64();
        if raw > Self::MAX_TIMESTAMP_MS {
            return Err(DomainError::InvalidEnvelopeId {
                reason: format!(
                    "timestamp_ms ({raw}) exceeds 48-bit UUIDv7 maximum ({})",
                    Self::MAX_TIMESTAMP_MS
                ),
            });
        }
        u64::try_from(raw).map_err(|_| DomainError::InvalidEnvelopeId {
            reason: format!("timestamp_ms ({raw}) must be non-negative"),
        })
    }

    fn from_uuid(uuid: Uuid) -> Self {
        let canonical = uuid.hyphenated().to_string();
        Self { uuid, canonical }
    }
}

impl fmt::Debug for EnvelopeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("EnvelopeId").field(&self.canonical).finish()
    }
}

impl fmt::Display for EnvelopeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

impl AsRef<str> for EnvelopeId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl TryFrom<String> for EnvelopeId {
    type Error = DomainError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl FromStr for EnvelopeId {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl From<EnvelopeId> for String {
    fn from(id: EnvelopeId) -> Self {
        id.canonical
    }
}

impl Serialize for EnvelopeId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical)
    }
}

impl<'de> Deserialize<'de> for EnvelopeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for EnvelopeId {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("EnvelopeId")
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "format": "uuid",
            "description": "Globally unique RFC 9562 UUID envelope identifier (canonical lowercase hyphenated form)."
        })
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
