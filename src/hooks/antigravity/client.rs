//! Antigravity local `ConversationService` HTTP client and environment helpers.

use std::time::{Duration, Instant};

use reqwest::Client;
use serde_json::{Value, json};

use crate::hooks::HookError;
use crate::util::xdg::non_empty_trimmed;

/// Bounded TCP connect timeout for Antigravity's local loopback `ConversationService`.
pub const CONVERSATION_SERVICE_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
/// Bounded end-to-end request timeout for Antigravity's local loopback `ConversationService`.
pub const CONVERSATION_SERVICE_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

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
    /// preferring `stdin_conversation_id` (hook payload `conversationId`) over
    /// `ANTIGRAVITY_CONVERSATION_ID` from the environment.
    pub fn from_env_with_lookup<F>(stdin_conversation_id: Option<&str>, lookup: F) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let ls_address = lookup("ANTIGRAVITY_LS_ADDRESS");
        let csrf_token = lookup("ANTIGRAVITY_CSRF_TOKEN");
        let env_conversation_id = lookup("ANTIGRAVITY_CONVERSATION_ID");
        let conversation_id = non_empty_trimmed(stdin_conversation_id)
            .or_else(|| non_empty_trimmed(env_conversation_id.as_deref()));
        Self::from_parts(
            ls_address.as_deref(),
            csrf_token.as_deref(),
            conversation_id,
        )
    }

    /// Reads `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and
    /// `ANTIGRAVITY_CONVERSATION_ID` from the process environment, preferring
    /// `stdin_conversation_id` (hook stdin `conversationId`) and falling back to
    /// `ANTIGRAVITY_CONVERSATION_ID` when absent or blank.
    pub fn from_env_with_fallback_conversation_id(
        stdin_conversation_id: Option<&str>,
    ) -> Option<Self> {
        Self::from_env_with_lookup(stdin_conversation_id, |key| std::env::var(key).ok())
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

/// Normalizes a `localhost` loopback `ConversationService` address to IPv4 `127.0.0.1`
/// to avoid dual-stack IPv6 (`::1`) connect stalls when the local language server listens
/// only on IPv4 loopback.
///
/// Explicit IP addresses (including IPv4 `127.0.0.1:<port>` and bracketed IPv6
/// `[::1]:<port>`) and non-`localhost` hostnames are preserved verbatim (modulo trimming).
#[must_use]
pub fn normalize_loopback_address(ls_address: &str) -> String {
    let trimmed = ls_address.trim().trim_end_matches('/');
    if let Some((host, port)) = trimmed.rsplit_once(':') {
        if host.eq_ignore_ascii_case("localhost") {
            return format!("127.0.0.1:{port}");
        }
    } else if trimmed.eq_ignore_ascii_case("localhost") {
        return "127.0.0.1".to_owned();
    }
    trimmed.to_owned()
}

/// Builds a loopback HTTP/1.1 client configured with explicit connect and request timeouts
/// and `no_proxy()` for Antigravity's local `ConversationService`.
pub fn conversation_service_client_with_timeouts(
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<Client, HookError> {
    Ok(Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .http1_only()
        .no_proxy()
        .build()?)
}

/// Builds a loopback HTTP client configured for Antigravity's local `ConversationService`.
pub fn conversation_service_client() -> Result<Client, HookError> {
    conversation_service_client_with_timeouts(
        CONVERSATION_SERVICE_CONNECT_TIMEOUT,
        CONVERSATION_SERVICE_REQUEST_TIMEOUT,
    )
}

/// Reads the current conversation title from Antigravity's local `ConversationService`.
pub async fn get_conversation_title(
    client: &Client,
    env: &ConversationServiceEnv,
) -> Result<Option<String>, HookError> {
    let started = Instant::now();
    let address = normalize_loopback_address(&env.ls_address);
    let url = format!("http://{address}/product.v1.ConversationService/GetConversation");
    let result = async {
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
        Ok::<Option<String>, HookError>(extract_conversation_title(&body))
    }
    .await;
    tracing::debug!(
        endpoint = "GetConversation",
        address = %address,
        elapsed_ms = started.elapsed().as_millis(),
        ok = result.is_ok(),
        "ConversationService request finished"
    );
    result
}

/// Updates the conversation title via Antigravity's local `ConversationService`.
pub async fn update_conversation_title(
    client: &Client,
    env: &ConversationServiceEnv,
    title: &str,
) -> Result<(), HookError> {
    let started = Instant::now();
    let address = normalize_loopback_address(&env.ls_address);
    let url = format!("http://{address}/product.v1.ConversationService/UpdateConversation");
    let result = async {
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
        Ok::<(), HookError>(())
    }
    .await;
    tracing::debug!(
        endpoint = "UpdateConversation",
        address = %address,
        elapsed_ms = started.elapsed().as_millis(),
        ok = result.is_ok(),
        "ConversationService request finished"
    );
    result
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
    fn conversation_service_env_prefers_stdin_conversation_id_and_falls_back_to_env() {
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
        // Non-empty stdin conversationId wins over ANTIGRAVITY_CONVERSATION_ID.
        let resolved_stdin =
            ConversationServiceEnv::from_env_with_lookup(Some("stdin-conv"), |k| {
                env_with_id.get(k).cloned()
            });
        assert_eq!(
            resolved_stdin,
            Some(ConversationServiceEnv {
                ls_address: "127.0.0.1:4321".to_owned(),
                csrf_token: "tok-1".to_owned(),
                conversation_id: "stdin-conv".to_owned(),
            })
        );

        // Blank or absent stdin conversationId falls back to ANTIGRAVITY_CONVERSATION_ID.
        let resolved_env = ConversationServiceEnv::from_env_with_lookup(Some("   "), |k| {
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

    #[test]
    fn normalize_loopback_address_rewrites_localhost_to_ipv4_and_preserves_explicit_hosts() {
        assert_eq!(
            normalize_loopback_address("localhost:4321"),
            "127.0.0.1:4321"
        );
        assert_eq!(
            normalize_loopback_address("  LOCALHOST:4321/  "),
            "127.0.0.1:4321"
        );
        assert_eq!(normalize_loopback_address("localhost"), "127.0.0.1");
        assert_eq!(
            normalize_loopback_address("127.0.0.1:4321"),
            "127.0.0.1:4321"
        );
        assert_eq!(normalize_loopback_address("[::1]:4321"), "[::1]:4321");
        assert_eq!(
            normalize_loopback_address("localhost.localdomain:4321"),
            "localhost.localdomain:4321"
        );
    }

    #[tokio::test]
    async fn conversation_service_client_bounds_slow_responses_and_accepts_localhost_address() {
        use axum::routing::post;
        use axum::{Json, Router};
        use std::sync::{Arc, Mutex};
        use tokio::net::TcpListener;
        use tokio::sync::oneshot;

        let (entered_tx, entered_rx) = oneshot::channel::<()>();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let app = Router::new()
            .route(
                "/product.v1.ConversationService/GetConversation",
                post(|| async {
                    Json(json!({
                        "id": "conv-localhost",
                        "annotations": { "title": "fast-title" },
                    }))
                }),
            )
            .route(
                "/product.v1.ConversationService/UpdateConversation",
                post(move || {
                    let entered_tx = Arc::clone(&entered_tx);
                    async move {
                        if let Some(tx) = entered_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        Json(json!({}))
                    }
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let env = ConversationServiceEnv {
            ls_address: format!("localhost:{port}"),
            csrf_token: "csrf-test".to_owned(),
            conversation_id: "conv-localhost".to_owned(),
        };

        let client = conversation_service_client_with_timeouts(
            Duration::from_millis(200),
            Duration::from_millis(150),
        )
        .unwrap();

        // Fast GetConversation via `localhost:<port>` succeeds through IPv4 loopback normalization.
        let title = get_conversation_title(&client, &env).await.unwrap();
        assert_eq!(title.as_deref(), Some("fast-title"));

        // Slow UpdateConversation fails fast within the bounded request timeout.
        let req =
            tokio::spawn(
                async move { update_conversation_title(&client, &env, "slow-title").await },
            );
        entered_rx.await.unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(160)).await;

        let err = req
            .await
            .unwrap()
            .expect_err("slow UpdateConversation must time out");
        match err {
            HookError::Http(reqwest_err) => {
                assert!(
                    reqwest_err.is_timeout(),
                    "expected timeout error, got: {reqwest_err}"
                );
            }
            other => panic!("expected HookError::Http timeout, got: {other:?}"),
        }
        server.abort();
    }
}
