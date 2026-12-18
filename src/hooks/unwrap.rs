//! Depth-bounded recursive MCP tool-response JSON unwrapping shared across hooks.

use serde_json::{Map, Value};

/// Maximum recursion depth for unwrapping nested MCP tool-response envelopes.
pub const MAX_TOOL_RESPONSE_UNWRAP_DEPTH: u8 = 6;

const TOOL_RESPONSE_WRAPPER_KEYS: &[&str] = &[
    "structuredContent",
    "structured_content",
    "content",
    "result",
    "output",
    "toolOutput",
    "tool_output",
    "toolResponse",
    "tool_response",
    "toolResult",
    "tool_result",
    "response",
    "data",
    "payload",
    "text",
    "value",
    "body",
];

/// Recursively unwraps an MCP tool-response JSON value until an object satisfying `matches`
/// is found, bounded by [`MAX_TOOL_RESPONSE_UNWRAP_DEPTH`].
///
/// Handles direct JSON objects, MCP `"content"` text blocks, nested wrapper keys (such as
/// `"structuredContent"`, `"result"`, `"output"`, `"response"`, `"data"`, and `"text"`),
/// arrays, and JSON-encoded strings.
pub fn unwrap_tool_response_json_matching<F>(value: &Value, matches: F) -> Option<Value>
where
    F: Fn(&Map<String, Value>) -> bool,
{
    unwrap_tool_response_at_depth(value, &matches, 0)
}

fn unwrap_tool_response_at_depth<F>(value: &Value, matches: &F, depth: u8) -> Option<Value>
where
    F: Fn(&Map<String, Value>) -> bool,
{
    if depth > MAX_TOOL_RESPONSE_UNWRAP_DEPTH {
        return None;
    }
    match value {
        Value::Object(map) => {
            if matches(map) {
                return Some(value.clone());
            }
            TOOL_RESPONSE_WRAPPER_KEYS
                .iter()
                .filter_map(|key| map.get(*key))
                .find_map(|inner| unwrap_tool_response_at_depth(inner, matches, depth + 1))
        }
        Value::Array(items) => items
            .iter()
            .find_map(|item| unwrap_tool_response_at_depth(item, matches, depth + 1)),
        Value::String(raw) => serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|parsed| unwrap_tool_response_at_depth(&parsed, matches, depth + 1)),
        Value::Null | Value::Bool(_) | Value::Number(_) => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    fn has_target(map: &Map<String, Value>) -> bool {
        map.get("target").and_then(Value::as_str) == Some("ok")
    }

    #[test]
    fn unwraps_direct_object_and_rejects_primitives_and_unmatched_keys() {
        let direct = json!({ "target": "ok", "extra": 1 });
        assert_eq!(
            unwrap_tool_response_json_matching(&direct, has_target),
            Some(direct)
        );

        // Non-wrapper keys (such as `messages`) must never be traversed.
        let hidden = json!({ "messages": [{ "target": "ok" }] });
        assert_eq!(
            unwrap_tool_response_json_matching(&hidden, has_target),
            None
        );

        for primitive in [
            json!(null),
            json!(true),
            json!(42),
            json!("not valid json"),
            json!("\"just a json string\""),
        ] {
            assert_eq!(
                unwrap_tool_response_json_matching(&primitive, has_target),
                None,
                "expected None for {primitive}"
            );
        }
    }

    #[test]
    fn unwraps_mcp_content_blocks_arrays_and_nested_wrapper_keys() {
        let leaf = json!({ "target": "ok" });

        let cases = [
            // MCP content array with leading non-matching text block and JSON string in second block.
            json!({
                "content": [
                    { "type": "text", "text": "plain status note" },
                    { "type": "text", "text": leaf.to_string() }
                ]
            }),
            // Top-level array of content blocks with embedded object.
            json!([
                { "type": "text", "text": leaf }
            ]),
            // Top-level array of JSON-encoded strings.
            json!([leaf.to_string()]),
            // Nested wrapper keys: result -> output -> response -> text.
            json!({
                "result": {
                    "output": {
                        "response": {
                            "text": leaf.to_string()
                        }
                    }
                }
            }),
            // Double-encoded JSON string wrapping MCP content blocks.
            json!(
                json!({
                    "content": [{ "type": "text", "text": leaf.to_string() }]
                })
                .to_string()
            ),
            // Structured content wrapper.
            json!({ "structuredContent": leaf }),
        ];

        for (idx, input) in cases.iter().enumerate() {
            assert_eq!(
                unwrap_tool_response_json_matching(input, has_target),
                Some(leaf.clone()),
                "case {idx} failed for input: {input}"
            );
        }
    }

    #[test]
    fn enforces_recursion_depth_cap() {
        let leaf = json!({ "target": "ok" });

        // Exactly MAX_TOOL_RESPONSE_UNWRAP_DEPTH wrapper layers succeeds.
        let at_limit = (0..MAX_TOOL_RESPONSE_UNWRAP_DEPTH)
            .fold(leaf.clone(), |acc, _| json!({ "result": acc }));
        assert_eq!(
            unwrap_tool_response_json_matching(&at_limit, has_target),
            Some(leaf.clone())
        );

        // One layer deeper than MAX_TOOL_RESPONSE_UNWRAP_DEPTH returns None.
        let over_limit = json!({ "result": at_limit });
        assert_eq!(
            unwrap_tool_response_json_matching(&over_limit, has_target),
            None
        );

        // Repeated JSON string encoding is also bounded by MAX_TOOL_RESPONSE_UNWRAP_DEPTH.
        let string_at_limit = (0..MAX_TOOL_RESPONSE_UNWRAP_DEPTH)
            .fold(leaf.clone(), |acc, _| Value::String(acc.to_string()));
        assert_eq!(
            unwrap_tool_response_json_matching(&string_at_limit, has_target),
            Some(leaf)
        );

        let string_over_limit = Value::String(string_at_limit.to_string());
        assert_eq!(
            unwrap_tool_response_json_matching(&string_over_limit, has_target),
            None
        );
    }
}
