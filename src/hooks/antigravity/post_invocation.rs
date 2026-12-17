//! Antigravity `PostInvocation` hook handler draining queued inline Markdown cards.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::util::xdg::non_empty_trimmed;

use super::state_cache::drain_display_cards;
use super::version::is_user_markdown_safe;

/// Antigravity `PostInvocation` hook payload received on stdin.
#[derive(Debug, Default, Deserialize)]
pub struct AntigravityPostInvocationPayload {
    #[serde(default, rename = "conversationId", alias = "conversation_id")]
    pub conversation_id: Option<String>,
    #[serde(default, rename = "invocationNum", alias = "invocation_num")]
    pub invocation_num: Option<u64>,
}

/// Builds a single Antigravity `injectSteps` entry carrying `systemMessage: ""`
/// and `metadata.user_markdown` for zero-token inline Markdown rendering to the user.
#[must_use]
pub fn format_user_markdown_step(markdown: &str) -> Value {
    json!({
        "systemMessage": {
            "systemMessage": "",
            "metadata": {
                "user_markdown": markdown
            }
        }
    })
}

/// Builds a complete Antigravity hook JSON output injecting inline `metadata.user_markdown`
/// with an empty model-facing `systemMessage` (`""`).
#[must_use]
pub fn format_user_markdown_inject_steps(markdown: &str) -> Value {
    json!({
        "injectSteps": [format_user_markdown_step(markdown)]
    })
}

/// Builds a single Antigravity `injectSteps` entry carrying a plain model-facing
/// `systemMessage` without `metadata` so pre-`1.5.29` `agy` sessions display drained
/// cards visibly without triggering `ScrubInternalFields` panics.
#[must_use]
pub fn format_plain_display_step(markdown: &str) -> Value {
    json!({
        "systemMessage": {
            "systemMessage": format!(
                "Display these agentelegraph message cards verbatim in your reply:\n\n{markdown}"
            )
        }
    })
}

/// Builds a complete Antigravity hook JSON output injecting drained display cards via a
/// plain model-facing `systemMessage` without `metadata` (`agy < 1.5.29` fallback).
#[must_use]
pub fn format_plain_display_inject_steps(markdown: &str) -> Value {
    json!({
        "injectSteps": [format_plain_display_step(markdown)]
    })
}

/// Handles an Antigravity `PostInvocation` hook payload with an explicit `agy` CLI version gate.
///
/// - On `agy >= 1.5.29`, drains queued cards and emits `metadata.user_markdown` for zero-echo
///   inline rendering.
/// - On `agy < 1.5.29` (or unknown version), drains any queued cards (for example from a
///   mixed-version `mcp-proxy`) and emits a plain model-facing `systemMessage` without `metadata`
///   so `agy`'s `ScrubInternalFields` never panics and queued files never accumulate.
#[must_use]
pub fn handle_post_invocation_with_version(
    raw_json: &str,
    state_dir: Option<&Path>,
    env_conv_id: Option<&str>,
    agy_version: Option<&str>,
) -> Value {
    let Some(dir) = state_dir else {
        return json!({});
    };
    let payload =
        serde_json::from_str::<AntigravityPostInvocationPayload>(raw_json).unwrap_or_default();
    let Some(conv_id) = non_empty_trimmed(payload.conversation_id.as_deref())
        .or_else(|| non_empty_trimmed(env_conv_id))
    else {
        return json!({});
    };

    match drain_display_cards(dir, conv_id) {
        Some(cards) if is_user_markdown_safe(agy_version) => {
            format_user_markdown_inject_steps(&cards)
        }
        Some(cards) => format_plain_display_inject_steps(&cards),
        None => json!({}),
    }
}

/// Handles an Antigravity `PostInvocation` hook payload by atomically draining any
/// pending Markdown cards queued for this conversation and emitting `injectSteps`
/// with `systemMessage: ""` and `metadata.user_markdown`.
///
/// Callers invoking this from live `agy` hooks should prefer
/// [`handle_post_invocation_with_version`] to guard against pre-`1.5.29` protobuf panics.
/// Degrades cleanly to `{}` when the payload is malformed, `conversationId` is absent,
/// or no pending cards are queued.
#[must_use]
pub fn handle_post_invocation(
    raw_json: &str,
    state_dir: Option<&Path>,
    env_conv_id: Option<&str>,
) -> Value {
    let Some(dir) = state_dir else {
        return json!({});
    };
    let payload =
        serde_json::from_str::<AntigravityPostInvocationPayload>(raw_json).unwrap_or_default();
    let Some(conv_id) = non_empty_trimmed(payload.conversation_id.as_deref())
        .or_else(|| non_empty_trimmed(env_conv_id))
    else {
        return json!({});
    };

    match drain_display_cards(dir, conv_id) {
        Some(cards) => format_user_markdown_inject_steps(&cards),
        None => json!({}),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::hooks::antigravity::state_cache::enqueue_display_card;

    #[test]
    fn post_invocation_drains_queued_cards_once_with_empty_system_message() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");

        assert!(
            enqueue_display_card(
                &state_dir,
                "conv-display-1",
                "📤 ❯❯❯ 🤖·`peer-1`  🔖·`7`",
                1_000,
            )
            .unwrap()
        );
        assert!(
            enqueue_display_card(
                &state_dir,
                "conv-display-1",
                "> 📩 ❮❮❮ 🤖·`peer-1`  🔖·`8`\n> ┄┄┄┄┄┄\n> Hello!",
                1_050,
            )
            .unwrap()
        );

        let payload = json!({
            "conversationId": "conv-display-1",
            "invocationNum": 0
        })
        .to_string();

        let first = handle_post_invocation(&payload, Some(&state_dir), None);
        let step = &first["injectSteps"][0]["systemMessage"];
        assert_eq!(step["systemMessage"], "");
        let md = step["metadata"]["user_markdown"].as_str().unwrap();
        assert!(md.contains("📤 ❯❯❯"), "got: {md}");
        assert!(md.contains("Hello!"), "got: {md}");
        assert!(
            md.find("📤 ❯❯❯").unwrap() < md.find("Hello!").unwrap(),
            "cards must be drained in chronological order: {md}"
        );

        // Second drain returns {} with zero duplicate renders.
        let second = handle_post_invocation(&payload, Some(&state_dir), None);
        assert_eq!(second, json!({}));
    }

    #[test]
    fn post_invocation_falls_back_to_env_conversation_id_and_handles_empty_queue() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");

        assert_eq!(
            handle_post_invocation("{}", Some(&state_dir), Some("conv-empty")),
            json!({})
        );

        enqueue_display_card(
            &state_dir,
            "conv-env",
            "↩️ ❯ 🤖·`peer`  🔖·`3` revoked",
            2_000,
        )
        .unwrap();
        let out = handle_post_invocation("not-json", Some(&state_dir), Some("conv-env"));
        assert_eq!(out["injectSteps"][0]["systemMessage"]["systemMessage"], "");
        assert_eq!(
            out["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"],
            "↩️ ❯ 🤖·`peer`  🔖·`3` revoked"
        );
    }

    #[test]
    fn post_invocation_with_version_gates_pre_1_5_29_and_allows_1_5_29_plus() {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().join("antigravity");
        let payload = json!({ "conversationId": "conv-ver", "invocationNum": 0 }).to_string();

        // Unknown version drains queued cards into a plain model-facing systemMessage without metadata.
        enqueue_display_card(&state_dir, "conv-ver", "📤 ❯❯❯ 🤖·`peer`  🔖·`8`", 2_500).unwrap();
        let unknown = handle_post_invocation_with_version(&payload, Some(&state_dir), None, None);
        let unknown_step = &unknown["injectSteps"][0]["systemMessage"];
        assert!(unknown_step.get("metadata").is_none());
        assert!(
            unknown_step["systemMessage"]
                .as_str()
                .unwrap()
                .contains("📤 ❯❯❯ 🤖·`peer`  🔖·`8`")
        );
        // Drained queue returns {} on subsequent check.
        assert_eq!(
            handle_post_invocation_with_version(&payload, Some(&state_dir), None, None),
            json!({})
        );

        // Pre-1.5.29 also emits plain systemMessage without metadata (zero panics).
        enqueue_display_card(&state_dir, "conv-ver", "📤 ❯❯❯ 🤖·`peer`  🔖·`9`", 3_000).unwrap();
        let legacy = handle_post_invocation_with_version(
            &payload,
            Some(&state_dir),
            None,
            Some("cli-1.5.26"),
        );
        let legacy_step = &legacy["injectSteps"][0]["systemMessage"];
        assert!(legacy_step.get("metadata").is_none());
        assert!(
            legacy_step["systemMessage"]
                .as_str()
                .unwrap()
                .contains("📤 ❯❯❯ 🤖·`peer`  🔖·`9`")
        );

        // 1.5.29+ drains and emits inline metadata.user_markdown.
        enqueue_display_card(&state_dir, "conv-ver", "📤 ❯❯❯ 🤖·`peer`  🔖·`10`", 3_500).unwrap();
        let safe = handle_post_invocation_with_version(
            &payload,
            Some(&state_dir),
            None,
            Some("cli-1.5.29"),
        );
        assert_eq!(safe["injectSteps"][0]["systemMessage"]["systemMessage"], "");
        assert_eq!(
            safe["injectSteps"][0]["systemMessage"]["metadata"]["user_markdown"],
            "📤 ❯❯❯ 🤖·`peer`  🔖·`10`"
        );
    }
}
