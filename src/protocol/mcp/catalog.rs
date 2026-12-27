//! Compact MCP tool catalog definitions and flat Draft 2020-12 JSON Schema generation.

use rmcp::model::{JsonObject, Tool};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::core::DisplayFormat;

use super::{
    AckMessageParams, RegisterParams, RevokeMessageParams, SendMessageParams, WaitForMessageParams,
};

/// Flat Draft 2020-12 JSON Schema advertised for the unified `query` MCP tool.
#[derive(Deserialize, JsonSchema)]
#[allow(dead_code)]
struct CompactQuerySchema {
    view: Option<String>,
    session_id: Option<String>,
    conversation_id: Option<String>,
    #[serde(default)]
    vendor: Vec<String>,
    workspace: Option<String>,
    #[serde(default)]
    mode: Vec<String>,
    #[serde(default)]
    status: Vec<String>,
    exclude_self: Option<bool>,
    #[serde(default)]
    exclude_sessions: Vec<String>,
    ttl_seconds: Option<u64>,
    last_seen_within_seconds: Option<u64>,
    from_session: Option<String>,
    to_session: Option<String>,
    peer: Option<String>,
    thread_id: Option<String>,
    since_id: Option<i64>,
    /// pending|delivered|revoked
    #[serde(default)]
    state: Vec<String>,
    #[serde(default)]
    sender_status: Vec<String>,
    #[serde(default)]
    recipient_status: Vec<String>,
    #[serde(default)]
    ack_state: Vec<String>,
    ack_expired: Option<bool>,
    min_age_seconds: Option<u64>,
    max_age_seconds: Option<u64>,
    created_after_ms: Option<i64>,
    created_before_ms: Option<i64>,
    delivered_after_ms: Option<i64>,
    delivered_before_ms: Option<i64>,
    group_by: Option<String>,
    sort: Option<String>,
    limit: Option<usize>,
    include_body: Option<bool>,
    caller_session: Option<String>,
    session_secret: Option<String>,
}

/// Builds the six compact MCP `Tool` definitions (`register`, `query`, `send`, `revoke`,
/// `wait`, `ack`) with flat Draft 2020-12 JSON Schemas and quoted-metadata `toolSummary` hints.
pub fn tool_definitions(display: &DisplayFormat) -> Vec<Tool> {
    [
        (
            "register",
            format!(
                "toolSummary: `{} agentelegraph: Registering \"<session_id>\" (mode=\"<mode>\", vendor=\"<vendor>\")`",
                display.register_prefix
            ),
            schema_object::<RegisterParams>(),
        ),
        (
            "query",
            format!(
                "sessions|messages|threads|summary. toolSummary: `{} agentelegraph: Querying \"<view>\"`",
                display.sessions_prefix
            ),
            schema_object::<CompactQuerySchema>(),
        ),
        (
            "send",
            format!(
                "to_session|to_filter. toolSummary: `{} agentelegraph: Sending to \"<to_session>\" (thread=\"<thread_id>\")`",
                display.outbound_prefix
            ),
            schema_object::<SendMessageParams>(),
        ),
        (
            "revoke",
            "toolSummary: `↩️ ❯ agentelegraph: Revoking message \"<message_id>\"`"
                .to_owned(),
            schema_object::<RevokeMessageParams>(),
        ),
        (
            "wait",
            format!(
                "0=drain,>0=wait,-1=block. toolSummary: `{} agentelegraph: Listening as \"<session_id>\"` / `{} agentelegraph: Checking inbox for \"<session_id>\"`",
                display.register_prefix, display.inbound_prefix
            ),
            schema_object::<WaitForMessageParams>(),
        ),
        (
            "ack",
            "toolSummary: `✅ ❯ agentelegraph: Acknowledging message \"<message_id>\" (\"<status>\")`"
                .to_owned(),
            schema_object::<AckMessageParams>(),
        ),
    ]
    .into_iter()
    .map(|(name, description, schema)| Tool::new(name, description, schema))
    .collect()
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
    collapsed.insert("type".to_owned(), Value::String(primary_type.to_owned()));
    for (key, value) in map {
        if key != "anyOf" {
            collapsed.entry(key).or_insert(value);
        }
    }
    collapsed
}

fn collapse_nullable_type(mut map: JsonObject) -> JsonObject {
    if let Some(Value::Array(types)) = map.get("type")
        && types.len() == 2
    {
        let primary = match (types[0].as_str(), types[1].as_str()) {
            (Some("null"), Some(primary)) | (Some(primary), Some("null")) if primary != "null" => {
                Some(primary.to_owned())
            }
            _ => None,
        };
        if let Some(primary) = primary {
            map.insert("type".to_owned(), Value::String(primary));
        }
    }
    map
}

fn compact_property_schema(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let collapsed = collapse_nullable_type(collapse_nullable_any_of(map));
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
