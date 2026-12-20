//! Pure, secret-safe session `metadata` and `conversation_id` helpers for harness hooks.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::core::{
    MAX_SESSION_METADATA_ENTRIES, MAX_SESSION_METADATA_KEY_BYTES, MAX_SESSION_METADATA_VALUE_BYTES,
    validate_conversation_id,
};
use crate::util::xdg::non_empty_trimmed;

/// Case-insensitive key substrings that must never be copied into session `metadata`.
const FORBIDDEN_METADATA_KEY_SUBSTRINGS: &[&str] = &[
    "secret",
    "token",
    "password",
    "passwd",
    "credential",
    "api_key",
    "apikey",
    "auth",
    "bearer",
    "cookie",
    "csrf",
];

/// Returns `true` when `key` is a bounded, control-character-free, non-secret metadata key.
#[must_use]
pub fn is_safe_metadata_key(key: &str) -> bool {
    let trimmed = key.trim();
    if trimmed.is_empty()
        || trimmed != key
        || trimmed.len() > MAX_SESSION_METADATA_KEY_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !FORBIDDEN_METADATA_KEY_SUBSTRINGS
        .iter()
        .any(|forbidden| lower.contains(forbidden))
}

fn normalize_safe_metadata_value(raw: &str) -> Option<String> {
    let trimmed = non_empty_trimmed(Some(raw))?;
    if trimmed.len() > MAX_SESSION_METADATA_VALUE_BYTES || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Filters and normalizes candidate session metadata entries, dropping blank, oversized,
/// control-character, or secret-like keys (such as `session_secret` or
/// `ANTIGRAVITY_CSRF_TOKEN`) and capping output at [`MAX_SESSION_METADATA_ENTRIES`].
#[must_use]
pub fn sanitize_safe_metadata(raw: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    raw.iter()
        .filter(|(key, _)| is_safe_metadata_key(key))
        .filter_map(|(key, value)| {
            normalize_safe_metadata_value(value).map(|clean| (key.clone(), clean))
        })
        .take(MAX_SESSION_METADATA_ENTRIES)
        .collect()
}

/// Validates and normalizes an optional `conversation_id` for hook injection, returning
/// `None` for missing, blank, oversized, or control-character strings.
#[must_use]
pub fn normalize_injectable_conversation_id(raw: Option<&str>) -> Option<String> {
    validate_conversation_id(raw).ok().flatten()
}

fn is_missing_metadata_entry(map: &Map<String, Value>, key: &str) -> bool {
    match map.get(key) {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    }
}

/// Computes a merged `metadata` JSON object by inserting missing safe entries from
/// `candidates` into `existing_args["metadata"]` without overwriting explicit non-empty keys.
///
/// Returns `None` when no safe candidate keys need to be added (or when `existing_args`
/// already contains a non-object, non-null `metadata` value).
#[must_use]
pub fn merge_missing_metadata(
    existing_args: &Map<String, Value>,
    candidates: &BTreeMap<String, String>,
) -> Option<Value> {
    let safe_candidates = sanitize_safe_metadata(candidates);
    if safe_candidates.is_empty() {
        return None;
    }

    let mut merged = match existing_args.get("metadata") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(existing)) => existing.clone(),
        Some(_) => return None,
    };

    let mut changed = false;
    for (key, value) in safe_candidates {
        if !is_missing_metadata_entry(&merged, &key) {
            continue;
        }
        if !merged.contains_key(&key) && merged.len() >= MAX_SESSION_METADATA_ENTRIES {
            break;
        }
        merged.insert(key, Value::String(value));
        changed = true;
    }

    changed.then_some(Value::Object(merged))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sanitize_safe_metadata_strips_secrets_and_invalid_entries() {
        let raw = BTreeMap::from([
            ("cmux_pane".to_owned(), "  surface:7  ".to_owned()),
            (
                "transcript_path".to_owned(),
                "/tmp/claude/session.jsonl".to_owned(),
            ),
            ("session_secret".to_owned(), "sec-do-not-leak".to_owned()),
            (
                "ANTIGRAVITY_CSRF_TOKEN".to_owned(),
                "csrf-do-not-leak".to_owned(),
            ),
            ("api_key".to_owned(), "sk-123".to_owned()),
            ("auth_header".to_owned(), "Bearer xyz".to_owned()),
            ("blank_value".to_owned(), "   ".to_owned()),
            ("control_val".to_owned(), "line1\nline2".to_owned()),
            ("  padded_key  ".to_owned(), "val".to_owned()),
        ]);

        assert_eq!(
            sanitize_safe_metadata(&raw),
            BTreeMap::from([
                ("cmux_pane".to_owned(), "surface:7".to_owned()),
                (
                    "transcript_path".to_owned(),
                    "/tmp/claude/session.jsonl".to_owned(),
                ),
            ])
        );
    }

    #[test]
    fn merge_missing_metadata_preserves_explicit_keys_and_fills_missing_or_blank() {
        let existing = json!({
            "metadata": {
                "cmux_pane": "surface:explicit",
                "tmux_pane": "   ",
                "role": "worker"
            }
        })
        .as_object()
        .unwrap()
        .clone();

        let candidates = BTreeMap::from([
            ("cmux_pane".to_owned(), "surface:env".to_owned()),
            ("tmux_pane".to_owned(), "%5".to_owned()),
            ("cmux_workspace".to_owned(), "ws-1".to_owned()),
            ("session_secret".to_owned(), "sec-hidden".to_owned()),
        ]);

        assert_eq!(
            merge_missing_metadata(&existing, &candidates),
            Some(json!({
                "cmux_pane": "surface:explicit",
                "tmux_pane": "%5",
                "cmux_workspace": "ws-1",
                "role": "worker"
            }))
        );

        // No change returns None so callers can emit plain HookDecision::Allow.
        let complete = json!({
            "metadata": {
                "cmux_pane": "surface:explicit",
                "tmux_pane": "%5",
                "cmux_workspace": "ws-1"
            }
        })
        .as_object()
        .unwrap()
        .clone();
        assert_eq!(merge_missing_metadata(&complete, &candidates), None);
    }

    #[test]
    fn merge_missing_metadata_leaves_non_object_metadata_untouched() {
        let malformed = json!({ "metadata": "not-an-object" })
            .as_object()
            .unwrap()
            .clone();
        let candidates = BTreeMap::from([("cmux_pane".to_owned(), "surface:1".to_owned())]);
        assert_eq!(merge_missing_metadata(&malformed, &candidates), None);
    }
}
