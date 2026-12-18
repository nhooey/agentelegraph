//! MCP tool parameter/response schemas and `Tool` definitions.

use std::collections::BTreeMap;

use rmcp::model::{JsonObject, Tool};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::core::{
    AckStatus, DeliveryState, DeliveryStatus, DisplayFormat, IdempotencyKey, MessageId,
    MessageRecord, PeerSummary, RecipientStatus, RegisterMode, SessionFilter, SessionId,
    SessionRecord, TimestampMs,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RegisterParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// antigravity|claude-code|codex|opencode
    pub vendor: String,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_claude_channel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    /// listen|on-demand|send-only
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub mode: Option<RegisterMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_recent_messages: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterResponse {
    pub session: SessionRecord,
    pub session_secret: String,
    pub created: bool,
    pub mode: RegisterMode,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
    pub echo_inbound_rendered: bool,
    pub unread_count: usize,
    pub active_peers: Vec<PeerSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_messages: Option<Vec<MessageRecord>>,
}

#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct CompactSessionFilterSchema {
    session_id: Option<String>,
    #[serde(default)]
    vendor: Vec<String>,
    workspace: Option<String>,
    /// listen|on-demand|send-only
    #[serde(default)]
    mode: Vec<String>,
    /// listening|idle|stale
    #[serde(default)]
    status: Vec<String>,
    exclude_self: Option<bool>,
    #[serde(default)]
    exclude_sessions: Vec<String>,
    ttl_seconds: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ListSessionsParams {
    pub ttl_seconds: Option<u64>,
    #[serde(default)]
    #[schemars(with = "Option<CompactSessionFilterSchema>")]
    pub filter: Option<SessionFilter>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListSessionsResponse {
    pub sessions: Vec<PeerSummary>,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SendMessageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<CompactSessionFilterSchema>")]
    pub to_filter: Option<SessionFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_recipients: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_recipients: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    pub body: String,
    /// Subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reply_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_ack: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_timeout_seconds: Option<u64>,
}

const fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// Lean delivery metadata for an outbound message in [`SendMessageResponse`].
///
/// Omits `body` because the caller just supplied it in the `send_message` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessageSummary {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub idempotency_key: Option<IdempotencyKey>,
    pub metadata: BTreeMap<String, String>,
    pub status: DeliveryStatus,
    pub created_at: TimestampMs,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
}

impl From<MessageRecord> for SentMessageSummary {
    fn from(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            idempotency_key: msg.idempotency_key,
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_timeout_seconds: msg.ack_timeout_seconds,
        }
    }
}

#[derive(Serialize)]
struct SentMessageSummaryWireRef<'a> {
    id: MessageId,
    from_session: &'a SessionId,
    to_session: &'a SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: &'a Option<IdempotencyKey>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    metadata: &'a BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    require_ack: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_timeout_seconds: Option<u64>,
}

impl Serialize for SentMessageSummary {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, delivered_at, revoked_at) = self.status.to_parts();
        SentMessageSummaryWireRef {
            id: self.id,
            from_session: &self.from_session,
            to_session: &self.to_session,
            thread_id: &self.thread_id,
            idempotency_key: &self.idempotency_key,
            metadata: &self.metadata,
            state,
            created_at: self.created_at,
            delivered_at,
            revoked_at,
            require_ack: self.require_ack,
            ack_timeout_seconds: self.ack_timeout_seconds,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
struct SentMessageSummaryWire {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    idempotency_key: Option<IdempotencyKey>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(default)]
    delivered_at: Option<TimestampMs>,
    #[serde(default)]
    revoked_at: Option<TimestampMs>,
    #[serde(default)]
    require_ack: bool,
    #[serde(default)]
    ack_timeout_seconds: Option<u64>,
}

impl<'de> Deserialize<'de> for SentMessageSummary {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = SentMessageSummaryWire::deserialize(deserializer)?;
        let status = DeliveryStatus::from_parts(wire.state, wire.delivered_at, wire.revoked_at)
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: wire.id,
            from_session: wire.from_session,
            to_session: wire.to_session,
            thread_id: wire.thread_id,
            idempotency_key: wire.idempotency_key,
            metadata: wire.metadata,
            status,
            created_at: wire.created_at,
            require_ack: wire.require_ack,
            ack_timeout_seconds: wire.ack_timeout_seconds,
        })
    }
}

/// Per-recipient delivery outcome included in multi-recipient `send_message` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientDelivery {
    pub message: SentMessageSummary,
    pub pushed_via_claude_channel: bool,
    pub recipient_status: RecipientStatus,
    pub recipient_last_seen_at: TimestampMs,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendMessageResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<SentMessageSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed_via_claude_channel: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_status: Option<RecipientStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_last_seen_at: Option<TimestampMs>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliveries: Option<Vec<RecipientDelivery>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_sessions: Option<Vec<SessionId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipients_count: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deduplicated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<WaitMessageItem>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_timed_out: bool,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevokeMessageParams {
    pub message_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokeMessageResponse {
    pub message: MessageRecord,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AckMessageParams {
    pub message_id: i64,
    /// accepted|started|finished|failed
    #[schemars(with = "String")]
    pub status: AckStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AckMessageResponse {
    pub message: MessageRecord,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WaitForMessageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// listen|on-demand|send-only
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub mode: Option<RegisterMode>,
}

/// Wire representation of an inbound message in [`WaitForMessageResponse`].
///
/// Carries compact delivery metadata and includes `body` only when the response
/// does not already carry a rendered Markdown card (`rendered: None`), ensuring
/// each inbound message body is serialized at most once per response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitMessageItem {
    pub id: MessageId,
    pub from_session: SessionId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub body: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub status: DeliveryStatus,
    pub created_at: TimestampMs,
    pub require_ack: bool,
    pub ack_deadline_at_ms: Option<TimestampMs>,
    pub delivery_attempts: u32,
}

impl WaitMessageItem {
    /// Builds a wire item with `body` populated (used when `rendered` is omitted).
    pub fn with_body(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            body: Some(msg.body),
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_deadline_at_ms: msg.ack_deadline_at_ms,
            delivery_attempts: msg.delivery_attempts,
        }
    }

    /// Builds a metadata-only wire item omitting `body` (used when `rendered` carries the body).
    pub fn metadata_only(msg: MessageRecord) -> Self {
        Self {
            id: msg.id,
            from_session: msg.from_session,
            to_session: msg.to_session,
            thread_id: msg.thread_id,
            body: None,
            metadata: msg.metadata,
            status: msg.status,
            created_at: msg.created_at,
            require_ack: msg.require_ack,
            ack_deadline_at_ms: msg.ack_deadline_at_ms,
            delivery_attempts: msg.delivery_attempts,
        }
    }
}

#[derive(Serialize)]
struct WaitMessageItemWireRef<'a> {
    id: MessageId,
    from_session: &'a SessionId,
    to_session: &'a SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_id: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: &'a Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    metadata: &'a BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(skip_serializing_if = "Option::is_none")]
    delivered_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_at: Option<TimestampMs>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    require_ack: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ack_deadline_at_ms: Option<TimestampMs>,
    #[serde(skip_serializing_if = "is_zero_u32")]
    delivery_attempts: u32,
}

impl Serialize for WaitMessageItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, delivered_at, revoked_at) = self.status.to_parts();
        WaitMessageItemWireRef {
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
            require_ack: self.require_ack,
            ack_deadline_at_ms: self.ack_deadline_at_ms,
            delivery_attempts: self.delivery_attempts,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
struct WaitMessageItemWire {
    id: MessageId,
    from_session: SessionId,
    to_session: SessionId,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    metadata: BTreeMap<String, String>,
    state: DeliveryState,
    created_at: TimestampMs,
    #[serde(default)]
    delivered_at: Option<TimestampMs>,
    #[serde(default)]
    revoked_at: Option<TimestampMs>,
    #[serde(default)]
    require_ack: bool,
    #[serde(default)]
    ack_deadline_at_ms: Option<TimestampMs>,
    #[serde(default)]
    delivery_attempts: u32,
}

impl<'de> Deserialize<'de> for WaitMessageItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WaitMessageItemWire::deserialize(deserializer)?;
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
            require_ack: wire.require_ack,
            ack_deadline_at_ms: wire.ack_deadline_at_ms,
            delivery_attempts: wire.delivery_attempts,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForMessageResponse {
    pub messages: Vec<WaitMessageItem>,
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub broker_restarting: bool,
    pub echo_rendered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
}

/// Builds the six MCP `Tool` definitions with compact Draft 2020-12 JSON Schemas and dynamic `[display]` `toolSummary` hints.
pub fn tool_definitions(display: &DisplayFormat) -> Vec<Tool> {
    vec![
        Tool::new(
            "register",
            format!(
                "Register session. toolSummary: \"{} agentelegraph: Registering session\"",
                display.register_prefix
            ),
            schema_object::<RegisterParams>(),
        ),
        Tool::new(
            "list_sessions",
            format!(
                "List active peers (optional glob/facet filter). toolSummary: \"{} agentelegraph: Listing active sessions\"",
                display.sessions_prefix
            ),
            schema_object::<ListSessionsParams>(),
        ),
        Tool::new(
            "send_message",
            format!(
                "Send peer message (to_session or to_filter+max_recipients). toolSummary: \"{} agentelegraph: Sending message\"",
                display.outbound_prefix
            ),
            schema_object::<SendMessageParams>(),
        ),
        Tool::new(
            "revoke_message",
            "Revoke unread message. toolSummary: \"↩️ ❯ agentelegraph: Revoking message\""
                .to_owned(),
            schema_object::<RevokeMessageParams>(),
        ),
        Tool::new(
            "wait_for_message",
            format!(
                "Wait/drain inbox (0=drain,>0=wait,-1=block). toolSummary: \"{} agentelegraph: Listening for inbound messages\" / \"{} agentelegraph: Checking inbox\"",
                display.register_prefix, display.inbound_prefix
            ),
            schema_object::<WaitForMessageParams>(),
        ),
        Tool::new(
            "ack_message",
            "Update message status. toolSummary: \"✅ ❯ agentelegraph: Acknowledging message\""
                .to_owned(),
            schema_object::<AckMessageParams>(),
        ),
    ]
}

fn collapse_nullable_any_of(map: JsonObject) -> JsonObject {
    let Some(Value::Array(variants)) = map.get("anyOf") else {
        return map;
    };
    if variants.len() != 2 {
        return map;
    }
    let is_null_variant = |v: &Value| {
        v.as_object().is_some_and(|obj| {
            obj.len() == 1 && obj.get("type").and_then(Value::as_str) == Some("null")
        })
    };
    let primary = if is_null_variant(&variants[0]) {
        variants[1].as_object()
    } else if is_null_variant(&variants[1]) {
        variants[0].as_object()
    } else {
        None
    };
    let Some(primary_obj) = primary else {
        return map;
    };
    let Some(primary_type) = primary_obj.get("type").and_then(Value::as_str) else {
        return map;
    };

    let mut collapsed = primary_obj.clone();
    collapsed.insert(
        "type".to_owned(),
        Value::Array(vec![
            Value::String(primary_type.to_owned()),
            Value::String("null".to_owned()),
        ]),
    );
    for (key, value) in map {
        if key != "anyOf" {
            collapsed.entry(key).or_insert(value);
        }
    }
    collapsed
}

fn compact_property_schema(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let collapsed = collapse_nullable_any_of(map);
            Value::Object(
                collapsed
                    .into_iter()
                    .filter(|(key, _)| {
                        !matches!(key.as_str(), "default" | "format" | "minimum" | "title")
                    })
                    .map(|(key, val)| match (key.as_str(), val) {
                        ("properties", Value::Object(props)) => (
                            key,
                            Value::Object(
                                props
                                    .into_iter()
                                    .map(|(prop_name, prop_schema)| {
                                        (prop_name, compact_property_schema(prop_schema))
                                    })
                                    .collect(),
                            ),
                        ),
                        ("items", item_schema) => (key, compact_property_schema(item_schema)),
                        (_, other) => (key, other),
                    })
                    .collect(),
            )
        }
        other @ (Value::Null
        | Value::Bool(_)
        | Value::Number(_)
        | Value::String(_)
        | Value::Array(_)) => other,
    }
}

fn compact_schema_map(map: JsonObject) -> JsonObject {
    map.into_iter()
        .filter(|(key, _)| !matches!(key.as_str(), "title" | "description"))
        .map(|(key, value)| match (key.as_str(), value) {
            ("properties", Value::Object(props)) => (
                key,
                Value::Object(
                    props
                        .into_iter()
                        .map(|(prop_name, prop_schema)| {
                            (prop_name, compact_property_schema(prop_schema))
                        })
                        .collect(),
                ),
            ),
            (_, other) => (key, other),
        })
        .collect()
}

fn schema_object<T: JsonSchema>() -> JsonObject {
    let settings = schemars::generate::SchemaSettings::draft2020_12().with(|s| {
        s.inline_subschemas = true;
    });
    let schema = settings.into_generator().into_root_schema_for::<T>();
    match serde_json::to_value(schema) {
        Ok(Value::Object(map)) => compact_schema_map(map),
        _ => JsonObject::new(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    fn shipped_display_format() -> DisplayFormat {
        crate::config::load_shipped_defaults()
            .unwrap()
            .config
            .display
    }

    #[test]
    fn tool_schemas_are_flat_draft_2020_12_without_defs_or_polymorphic_refs() {
        let tools = tool_definitions(&shipped_display_format());
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(
            names,
            [
                "register",
                "list_sessions",
                "send_message",
                "revoke_message",
                "wait_for_message",
                "ack_message",
            ]
        );

        for tool in &tools {
            let schema = tool.schema_as_json_value();
            assert_eq!(
                schema.get("$schema").and_then(Value::as_str),
                Some("https://json-schema.org/draft/2020-12/schema"),
                "tool {} must preserve Draft 2020-12 $schema",
                tool.name
            );
            assert_eq!(
                schema.get("type").and_then(Value::as_str),
                Some("object"),
                "tool {} root schema must be type: object",
                tool.name
            );

            let serialized_schema = serde_json::to_string(&schema).unwrap();
            for forbidden in [
                "$defs",
                "oneOf",
                "anyOf",
                "$ref",
                "\"default\"",
                "\"format\"",
                "\"minimum\"",
                "\"title\"",
                "\"additionalProperties\":false",
            ] {
                assert!(
                    !serialized_schema.contains(forbidden),
                    "tool {} schema unexpectedly contains {forbidden}: {serialized_schema}",
                    tool.name
                );
            }
        }

        let register = tools.iter().find(|t| t.name == "register").unwrap();
        assert_eq!(
            register.input_schema.get("required"),
            Some(&json!(["vendor", "workspace"]))
        );
        assert_eq!(
            register.input_schema["properties"]["mode"],
            json!({
                "description": "listen|on-demand|send-only",
                "type": ["string", "null"],
            })
        );
        assert_eq!(
            register.input_schema["properties"]["include_recent_messages"],
            json!({ "type": ["integer", "null"] })
        );

        let list = tools.iter().find(|t| t.name == "list_sessions").unwrap();
        assert!(list.input_schema.get("required").is_none());
        assert_eq!(
            list.input_schema["properties"]["ttl_seconds"],
            json!({ "type": ["integer", "null"] })
        );

        let send = tools.iter().find(|t| t.name == "send_message").unwrap();
        assert_eq!(send.input_schema.get("required"), Some(&json!(["body"])));
        assert_eq!(
            send.input_schema["properties"]["metadata"],
            json!({
                "additionalProperties": { "type": "string" },
                "type": "object",
            })
        );
        assert_eq!(
            send.input_schema["properties"]["wait_reply_seconds"],
            json!({ "type": ["integer", "null"] })
        );
        assert_eq!(
            send.input_schema["properties"]["idempotency_key"],
            json!({ "type": ["string", "null"] })
        );
        assert_eq!(
            send.input_schema["properties"]["require_ack"],
            json!({ "type": ["boolean", "null"] })
        );
        assert_eq!(
            send.input_schema["properties"]["ack_timeout_seconds"],
            json!({ "type": ["integer", "null"] })
        );
        assert!(
            list.input_schema["properties"]["filter"]
                .get("required")
                .is_none(),
            "list_sessions.filter must not mark optional Vec facets required"
        );
        assert!(
            send.input_schema["properties"]["to_filter"]
                .get("required")
                .is_none(),
            "send_message.to_filter must not mark optional Vec facets required"
        );
        for field in [
            "session_id",
            "vendor",
            "workspace",
            "mode",
            "status",
            "exclude_self",
            "exclude_sessions",
            "ttl_seconds",
        ] {
            assert!(
                list.input_schema["properties"]["filter"]["properties"]
                    .get(field)
                    .is_some(),
                "list_sessions.filter missing {field}"
            );
            assert!(
                send.input_schema["properties"]["to_filter"]["properties"]
                    .get(field)
                    .is_some(),
                "send_message.to_filter missing {field}"
            );
        }

        let revoke = tools.iter().find(|t| t.name == "revoke_message").unwrap();
        assert_eq!(
            revoke.input_schema.get("required"),
            Some(&json!(["message_id"]))
        );

        let wait = tools.iter().find(|t| t.name == "wait_for_message").unwrap();
        assert!(wait.input_schema.get("required").is_none());
        assert_eq!(
            wait.input_schema["properties"]["mode"],
            json!({
                "description": "listen|on-demand|send-only",
                "type": ["string", "null"],
            })
        );

        let ack = tools.iter().find(|t| t.name == "ack_message").unwrap();
        assert_eq!(
            ack.input_schema.get("required"),
            Some(&json!(["message_id", "status"]))
        );
        assert_eq!(
            ack.input_schema["properties"]["status"],
            json!({
                "description": "accepted|started|finished|failed",
                "type": "string",
            })
        );
        assert_eq!(
            ack.input_schema["properties"]["note"],
            json!({ "type": ["string", "null"] })
        );
    }

    #[test]
    fn params_deserialize_wire_compatible_with_valid_null_omitted_and_invalid_modes() {
        let reg_omitted: RegisterParams = serde_json::from_value(json!({
            "vendor": "antigravity",
            "workspace": "agentelegraph",
        }))
        .unwrap();
        assert_eq!(reg_omitted.mode, None);
        assert_eq!(reg_omitted.session_id, None);
        assert_eq!(reg_omitted.supports_claude_channel, None);
        assert_eq!(reg_omitted.session_secret, None);
        assert_eq!(reg_omitted.include_recent_messages, None);

        let reg_recent: RegisterParams = serde_json::from_value(json!({
            "vendor": "codex",
            "workspace": "agentelegraph",
            "include_recent_messages": 15,
        }))
        .unwrap();
        assert_eq!(reg_recent.include_recent_messages, Some(15));

        let reg_null: RegisterParams = serde_json::from_value(json!({
            "vendor": "antigravity",
            "workspace": "agentelegraph",
            "mode": null,
            "supports_claude_channel": null,
            "session_secret": null,
        }))
        .unwrap();
        assert_eq!(reg_null.mode, None);

        for (raw, expected) in [
            ("listen", RegisterMode::Listen),
            ("on-demand", RegisterMode::OnDemand),
            ("send-only", RegisterMode::SendOnly),
        ] {
            let parsed_reg: RegisterParams = serde_json::from_value(json!({
                "vendor": "codex",
                "workspace": "agentelegraph",
                "mode": raw,
            }))
            .unwrap();
            assert_eq!(parsed_reg.mode, Some(expected));

            let parsed_wait: WaitForMessageParams = serde_json::from_value(json!({
                "mode": raw,
            }))
            .unwrap();
            assert_eq!(parsed_wait.mode, Some(expected));
        }

        assert!(
            serde_json::from_value::<RegisterParams>(json!({
                "vendor": "antigravity",
                "workspace": "agentelegraph",
                "mode": "invalid-mode",
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<WaitForMessageParams>(json!({
                "mode": "invalid-mode",
            }))
            .is_err()
        );

        let wait_empty: WaitForMessageParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(wait_empty.mode, None);
        assert_eq!(wait_empty.timeout_seconds, None);

        let wait_null: WaitForMessageParams = serde_json::from_value(json!({
            "session_id": null,
            "timeout_seconds": null,
            "session_secret": null,
            "vendor": null,
            "workspace": null,
            "description": null,
            "mode": null,
        }))
        .unwrap();
        assert_eq!(wait_null.mode, None);

        let send_min: SendMessageParams = serde_json::from_value(json!({
            "to_session": "peer",
            "body": "hello",
        }))
        .unwrap();
        assert!(send_min.metadata.is_empty());
        assert_eq!(send_min.from_session, None);
        assert_eq!(send_min.wait_reply_seconds, None);

        let send_wait_reply: SendMessageParams = serde_json::from_value(json!({
            "to_session": "peer",
            "body": "question?",
            "wait_reply_seconds": 15,
            "idempotency_key": "req-42",
            "require_ack": true,
            "ack_timeout_seconds": 30,
        }))
        .unwrap();
        assert_eq!(send_wait_reply.wait_reply_seconds, Some(15));
        assert_eq!(send_wait_reply.idempotency_key.as_deref(), Some("req-42"));
        assert_eq!(send_wait_reply.require_ack, Some(true));
        assert_eq!(send_wait_reply.ack_timeout_seconds, Some(30));

        let send_null_lease: SendMessageParams = serde_json::from_value(json!({
            "to_session": "peer",
            "body": "hello",
            "require_ack": null,
            "ack_timeout_seconds": null,
        }))
        .unwrap();
        assert_eq!(send_null_lease.require_ack, None);
        assert_eq!(send_null_lease.ack_timeout_seconds, None);

        let revoke_min: RevokeMessageParams = serde_json::from_value(json!({
            "message_id": 42,
        }))
        .unwrap();
        assert_eq!(revoke_min.message_id, 42);
        assert_eq!(revoke_min.from_session, None);

        let list_empty: ListSessionsParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(list_empty.ttl_seconds, None);

        let ack_min: AckMessageParams = serde_json::from_value(json!({
            "message_id": 17,
            "status": "accepted",
        }))
        .unwrap();
        assert_eq!(ack_min.message_id, 17);
        assert_eq!(ack_min.status, AckStatus::Accepted);
        assert_eq!(ack_min.note, None);
        assert_eq!(ack_min.session_id, None);
        assert_eq!(ack_min.session_secret, None);

        let ack_full: AckMessageParams = serde_json::from_value(json!({
            "message_id": 18,
            "status": "failed",
            "note": "compile failed",
            "session_id": "agnes",
            "session_secret": "sec-agnes",
        }))
        .unwrap();
        assert_eq!(ack_full.status, AckStatus::Failed);
        assert_eq!(ack_full.note.as_deref(), Some("compile failed"));
        assert!(
            serde_json::from_value::<AckMessageParams>(json!({
                "message_id": 18,
                "status": "unacked",
            }))
            .is_err()
        );
    }

    #[test]
    fn serialized_tool_catalog_stays_within_compact_byte_caps() {
        let tools = tool_definitions(&shipped_display_format());
        let sizes: BTreeMap<&str, usize> = tools
            .iter()
            .map(|tool| {
                (
                    tool.name.as_ref(),
                    serde_json::to_string(tool).unwrap().len(),
                )
            })
            .collect();
        let total: usize = sizes.values().sum();

        assert!(
            sizes["list_sessions"] <= 830,
            "list_sessions={} all={sizes:?} total={total}",
            sizes["list_sessions"]
        );
        assert!(
            sizes["revoke_message"] <= 385,
            "revoke_message={} all={sizes:?} total={total}",
            sizes["revoke_message"]
        );
        assert!(
            sizes["send_message"] <= 1_410,
            "send_message={} all={sizes:?} total={total}",
            sizes["send_message"]
        );
        assert!(
            sizes["register"] <= 690,
            "register={} all={sizes:?} total={total}",
            sizes["register"]
        );
        assert!(
            sizes["wait_for_message"] <= 650,
            "wait_for_message={} all={sizes:?} total={total}",
            sizes["wait_for_message"]
        );
        assert!(
            sizes["ack_message"] <= 520,
            "ack_message={} all={sizes:?} total={total}",
            sizes["ack_message"]
        );
        assert!(
            total <= 4_500,
            "catalog must stay <= 4500B: total={total} all={sizes:?}"
        );
    }

    #[test]
    fn tool_catalog_matches_golden_json_snapshot() {
        let tools = tool_definitions(&shipped_display_format());
        insta::with_settings!({ sort_maps => true }, {
            insta::assert_json_snapshot!("mcp_tool_catalog", tools);
        });
    }

    #[test]
    fn tool_descriptions_reflect_custom_display_prefixes() {
        let display = DisplayFormat {
            register_prefix: "REG >".to_owned(),
            inbound_prefix: "IN <".to_owned(),
            outbound_prefix: "OUT >".to_owned(),
            sessions_prefix: "LIST >".to_owned(),
            ..shipped_display_format()
        };
        let tools = tool_definitions(&display);
        let by_name: BTreeMap<&str, &str> = tools
            .iter()
            .map(|t| (t.name.as_ref(), t.description.as_deref().unwrap()))
            .collect();

        assert!(by_name["register"].contains("REG > agentelegraph: Registering session"));
        assert!(by_name["list_sessions"].contains("LIST > agentelegraph: Listing active sessions"));
        assert!(by_name["send_message"].contains("OUT > agentelegraph: Sending message"));
        assert!(by_name["revoke_message"].contains("agentelegraph: Revoking message"));
        assert!(
            by_name["wait_for_message"]
                .contains("REG > agentelegraph: Listening for inbound messages")
        );
        assert!(by_name["wait_for_message"].contains("IN < agentelegraph: Checking inbox"));
    }
}
