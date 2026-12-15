//! Antigravity `PostInvocation` hook handler draining queued inline Markdown cards.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::util::xdg::non_empty_trimmed;

use super::state_cache::drain_display_cards;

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

/// Handles an Antigravity `PostInvocation` hook payload by atomically draining any
/// pending Markdown cards queued for this conversation and emitting `injectSteps`
/// with `systemMessage: ""` and `metadata.user_markdown`.
///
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
}
