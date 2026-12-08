//! Antigravity local `ConversationService` HTTP client and environment helpers.

use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};

use crate::hooks::HookError;
use crate::util::xdg::non_empty_trimmed;

const CONVERSATION_SERVICE_TIMEOUT: Duration = Duration::from_secs(5);

/// Environment context for querying Antigravity's local `ConversationService`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationServiceEnv {
    pub ls_address: String,
    pub csrf_token: String,
    pub conversation_id: String,
}

impl ConversationServiceEnv {
    /// Builds `ConversationServiceEnv` from optional raw values, returning `None`
    /// if any required value is missing or blank.
    pub fn from_parts(
        ls_address: Option<&str>,
        csrf_token: Option<&str>,
        conversation_id: Option<&str>,
    ) -> Option<Self> {
        let clean = |val: Option<&str>| non_empty_trimmed(val).map(ToOwned::to_owned);
        Some(Self {
            ls_address: clean(ls_address)?,
            csrf_token: clean(csrf_token)?,
            conversation_id: clean(conversation_id)?,
        })
    }

    /// Resolves `ConversationServiceEnv` using an injectable environment lookup,
    /// preferring `ANTIGRAVITY_CONVERSATION_ID` from the environment and falling back
    /// to `fallback_conversation_id` when the environment variable is absent or blank.
    pub fn from_env_with_lookup<F>(
        fallback_conversation_id: Option<&str>,
        lookup: F,
    ) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let ls_address = lookup("ANTIGRAVITY_LS_ADDRESS");
        let csrf_token = lookup("ANTIGRAVITY_CSRF_TOKEN");
        let env_conversation_id = lookup("ANTIGRAVITY_CONVERSATION_ID");
        let conversation_id =
            non_empty_trimmed(env_conversation_id.as_deref()).or(fallback_conversation_id);
        Self::from_parts(
            ls_address.as_deref(),
            csrf_token.as_deref(),
            conversation_id,
        )
    }

    /// Reads `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and
    /// `ANTIGRAVITY_CONVERSATION_ID` from the process environment, falling back to
    /// `fallback_conversation_id` (such as hook stdin `conversationId`) when
    /// `ANTIGRAVITY_CONVERSATION_ID` is absent or blank.
    pub fn from_env_with_fallback_conversation_id(
        fallback_conversation_id: Option<&str>,
    ) -> Option<Self> {
        Self::from_env_with_lookup(fallback_conversation_id, |key| std::env::var(key).ok())
    }

    /// Reads `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and
    /// `ANTIGRAVITY_CONVERSATION_ID` from the process environment.
    ///
    /// Returns `None` when any variable is absent or blank (for example when
    /// Antigravity CLI does not inject `ANTIGRAVITY_*` into `PreToolUse` hook
    /// subprocesses).
    pub fn from_env() -> Option<Self> {
        Self::from_env_with_fallback_conversation_id(None)
    }
}

/// Pure extraction of a conversation's title from a `GetConversation` JSON response.
pub fn extract_conversation_title(body: &Value) -> Option<String> {
    body.get("annotations")
        .and_then(|a| a.get("title"))
        .or_else(|| {
            body.get("conversation")
                .and_then(|c| c.get("annotations"))
                .and_then(|a| a.get("title"))
        })
        .or_else(|| body.get("conversation").and_then(|c| c.get("title")))
        .or_else(|| body.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Builds a loopback HTTP client configured for Antigravity's local `ConversationService`.
pub fn conversation_service_client() -> Result<Client, HookError> {
    Ok(Client::builder()
        .timeout(CONVERSATION_SERVICE_TIMEOUT)
        .no_proxy()
        .build()?)
}

/// Reads the current conversation title from Antigravity's local `ConversationService`.
pub async fn get_conversation_title(
    client: &Client,
    env: &ConversationServiceEnv,
) -> Result<Option<String>, HookError> {
    let url = format!(
        "http://{}/product.v1.ConversationService/GetConversation",
        env.ls_address
    );
    let resp = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &env.csrf_token)
        .json(&json!({ "conversationId": env.conversation_id }))
        .send()
        .await?
        .error_for_status()?;
    let body: Value = resp.json().await?;
    Ok(extract_conversation_title(&body))
}

/// Updates the conversation title via Antigravity's local `ConversationService`.
pub async fn update_conversation_title(
    client: &Client,
    env: &ConversationServiceEnv,
    title: &str,
) -> Result<(), HookError> {
    let url = format!(
        "http://{}/product.v1.ConversationService/UpdateConversation",
        env.ls_address
    );
    let _ = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Connect-Protocol-Version", "1")
        .header("x-antigravity-csrf-token", &env.csrf_token)
        .json(&json!({
            "conversationId": env.conversation_id,
            "annotations": {
                "title": title,
            },
        }))
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn extract_conversation_title_supports_annotations_and_fallbacks() {
        assert_eq!(
            extract_conversation_title(&json!({
                "id": "c1",
                "annotations": { "title": "primary-title" },
                "conversation": { "title": "fallback" },
            }))
            .as_deref(),
            Some("primary-title")
        );
        assert_eq!(
            extract_conversation_title(&json!({
                "conversation": { "annotations": { "title": "nested-annotations" } }
            }))
            .as_deref(),
            Some("nested-annotations")
        );
        assert_eq!(
            extract_conversation_title(&json!({ "conversation": { "title": "conv-title" } }))
                .as_deref(),
            Some("conv-title")
        );
        assert_eq!(
            extract_conversation_title(&json!({ "title": "top-level" })).as_deref(),
            Some("top-level")
        );
        assert_eq!(
            extract_conversation_title(&json!({ "annotations": { "title": "   " } })),
            None
        );
    }

    #[test]
    fn conversation_service_env_prefers_env_conversation_id_and_uses_fallback() {
        let env_with_id = std::collections::BTreeMap::from([
            (
                "ANTIGRAVITY_LS_ADDRESS".to_owned(),
                "127.0.0.1:4321".to_owned(),
            ),
            ("ANTIGRAVITY_CSRF_TOKEN".to_owned(), "tok-1".to_owned()),
            (
                "ANTIGRAVITY_CONVERSATION_ID".to_owned(),
                "env-conv".to_owned(),
            ),
        ]);
        let resolved_env = ConversationServiceEnv::from_env_with_lookup(Some("stdin-conv"), |k| {
            env_with_id.get(k).cloned()
        });
        assert_eq!(
            resolved_env,
            Some(ConversationServiceEnv {
                ls_address: "127.0.0.1:4321".to_owned(),
                csrf_token: "tok-1".to_owned(),
                conversation_id: "env-conv".to_owned(),
            })
        );

        let env_without_id = std::collections::BTreeMap::from([
            (
                "ANTIGRAVITY_LS_ADDRESS".to_owned(),
                "127.0.0.1:4321".to_owned(),
            ),
            ("ANTIGRAVITY_CSRF_TOKEN".to_owned(), "tok-1".to_owned()),
        ]);
        let resolved_fallback =
            ConversationServiceEnv::from_env_with_lookup(Some("  stdin-conv  "), |k| {
                env_without_id.get(k).cloned()
            });
        assert_eq!(
            resolved_fallback,
            Some(ConversationServiceEnv {
                ls_address: "127.0.0.1:4321".to_owned(),
                csrf_token: "tok-1".to_owned(),
                conversation_id: "stdin-conv".to_owned(),
            })
        );

        let env_with_blank_id = std::collections::BTreeMap::from([
            (
                "ANTIGRAVITY_LS_ADDRESS".to_owned(),
                "127.0.0.1:4321".to_owned(),
            ),
            ("ANTIGRAVITY_CSRF_TOKEN".to_owned(), "tok-1".to_owned()),
            ("ANTIGRAVITY_CONVERSATION_ID".to_owned(), "   ".to_owned()),
        ]);
        assert_eq!(
            ConversationServiceEnv::from_env_with_lookup(Some("stdin-conv"), |k| {
                env_with_blank_id.get(k).cloned()
            }),
            Some(ConversationServiceEnv {
                ls_address: "127.0.0.1:4321".to_owned(),
                csrf_token: "tok-1".to_owned(),
                conversation_id: "stdin-conv".to_owned(),
            })
        );

        // Missing or blank fallback with no env ID yields None.
        assert_eq!(
            ConversationServiceEnv::from_env_with_lookup(None, |k| env_without_id.get(k).cloned()),
            None
        );
        assert_eq!(
            ConversationServiceEnv::from_env_with_lookup(Some("   "), |k| {
                env_without_id.get(k).cloned()
            }),
            None
        );

        // Missing CSRF token or LS address still yields None even with a fallback ID.
        let env_missing_csrf = std::collections::BTreeMap::from([(
            "ANTIGRAVITY_LS_ADDRESS".to_owned(),
            "127.0.0.1:4321".to_owned(),
        )]);
        assert_eq!(
            ConversationServiceEnv::from_env_with_lookup(Some("stdin-conv"), |k| {
                env_missing_csrf.get(k).cloned()
            }),
            None
        );
    }
}
