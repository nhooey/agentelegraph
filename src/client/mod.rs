//! Typed localhost HTTP clients for broker management endpoints
//! (`/healthz`, `/query`, `/sessions/register`, `/messages/{id}`, `/messages/{id}/status`,
//! `/messages/send`, `/messages/wait`, `/messages/revoke`, `/waiters/cancel`)
//! and Streamable HTTP MCP endpoints (`/mcp`).

pub mod mcp;

use std::net::SocketAddr;
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::Instant;

use crate::core::SessionId;
use crate::protocol::http::{
    AckMessageParams, AckMessageResponse, ApiErrorResponse, CancelTarget, CancelWaitersRequest,
    CancelWaitersResponse, CommandEnvelope, HEADER_SESSION_ID, HEADER_SESSION_SECRET,
    HealthResponse, MessageStatusResponse, Query, QueryResponse, RegisterParams, RegisterResponse,
    RevokeMessageParams, RevokeMessageResponse, SendMessageParams, SendMessageResponse,
    UpdateMessageStatusRequest, WaitForMessageParams, WaitForMessageResponse,
};

/// Default request timeout for interactive broker management commands (`status`, `query`, `cancel-waiter`).
pub const DEFAULT_CLIENT_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum TCP connect timeout for loopback HTTP requests so hooks degrade cleanly when the broker is down.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// Maximum total request timeout for loopback `POST /sessions/register` calls.
pub const DEFAULT_REGISTER_TIMEOUT: Duration = Duration::from_secs(2);

/// Default `/healthz` preflight timeout in milliseconds for `agentelegraph launch --check-broker`.
pub const DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS: u64 = 300;

/// Default `/healthz` timeout in milliseconds for `agentelegraph status`.
pub const DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS: u64 = 3_000;

/// Process exit code returned when `--check-broker` detects an unreachable or unhealthy broker
/// (`EX_UNAVAILABLE` from `<sysexits.h>`).
pub const EXIT_BROKER_UNAVAILABLE: u8 = 69;

/// Typed HTTP response envelope from a broker management endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerResponse<T> {
    pub url: String,
    pub status_code: u16,
    pub body: Result<T, ApiErrorResponse>,
}

impl<T> BrokerResponse<T> {
    /// Returns `true` when the broker responded with an HTTP 2xx status code.
    pub const fn is_success(&self) -> bool {
        self.status_code >= 200 && self.status_code < 300
    }
}

/// Typed response from `GET /healthz`, which returns [`HealthResponse`] for both `200 OK`
/// and `503 Service Unavailable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthzReply {
    pub url: String,
    pub status_code: u16,
    pub body: HealthResponse,
}

impl HealthzReply {
    /// Returns `true` when the broker responded with HTTP 2xx and `"status": "ok"`.
    pub fn is_healthy(&self) -> bool {
        (200..300).contains(&self.status_code) && self.body.is_ok()
    }

    /// Validates that the reply represents a healthy broker, returning
    /// [`BrokerClientError::Unhealthy`] otherwise.
    pub fn into_healthy(self) -> Result<Self, BrokerClientError> {
        if self.is_healthy() {
            return Ok(self);
        }

        let detail = self
            .body
            .error
            .filter(|error| !error.is_empty())
            .or_else(|| (!self.body.status.is_empty()).then_some(self.body.status))
            .unwrap_or_else(|| "unhealthy".to_owned());

        Err(BrokerClientError::Unhealthy {
            url: self.url,
            status_code: self.status_code,
            detail,
        })
    }
}

/// Errors returned by [`BrokerClient`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BrokerClientError {
    #[error("broker request timed out after {timeout_ms}ms at {url}")]
    TimedOut { url: String, timeout_ms: u64 },
    #[error("broker unreachable at {url}: {message}")]
    Unreachable { url: String, message: String },
    #[error("broker at {url} returned invalid JSON (HTTP {status_code}): {message}")]
    InvalidJson {
        url: String,
        status_code: u16,
        message: String,
    },
    #[error("broker unhealthy at {url} (HTTP {status_code}): {detail}")]
    Unhealthy {
        url: String,
        status_code: u16,
        detail: String,
    },
    #[error("broker did not become healthy at {url} within {timeout_ms}ms")]
    StartupTimedOut { url: String, timeout_ms: u64 },
}

impl BrokerClientError {
    /// Returns `true` when the broker could not be reached (connection error or timeout).
    pub const fn is_connectivity_error(&self) -> bool {
        matches!(self, Self::Unreachable { .. } | Self::TimedOut { .. })
    }
}

/// Typed localhost HTTP client over `protocol::http` DTOs.
///
/// Loopback proxies are disabled via `.no_proxy()` so proxy environment variables cannot stall
/// localhost management calls.
#[derive(Debug, Clone)]
pub struct BrokerClient {
    base_url: String,
    timeout: Duration,
    client: reqwest::Client,
}

impl BrokerClient {
    /// Creates a client targeting `http://<bind_addr>` with the given per-request timeout.
    pub fn from_socket_addr(
        bind_addr: SocketAddr,
        timeout: Duration,
    ) -> Result<Self, BrokerClientError> {
        Self::from_base_url(format!("http://{bind_addr}"), timeout)
    }

    /// Creates a client targeting an explicit base URL (trailing `/` trimmed).
    pub fn from_base_url(
        base_url: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, BrokerClientError> {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let connect_timeout = timeout.min(DEFAULT_CONNECT_TIMEOUT);
        let client = reqwest::Client::builder()
            .connect_timeout(connect_timeout)
            .no_proxy()
            .build()
            .map_err(|err| BrokerClientError::Unreachable {
                url: base_url.clone(),
                message: err.to_string(),
            })?;
        Ok(Self {
            base_url,
            timeout,
            client,
        })
    }

    /// Fetches `GET /healthz`.
    pub async fn healthz(&self) -> Result<HealthzReply, BrokerClientError> {
        let url = format!("{}/healthz", self.base_url);
        let resp = self
            .client
            .get(&url)
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|err| map_send_error(&url, self.timeout, &err))?;
        let status_code = resp.status().as_u16();
        let body = resp
            .json::<HealthResponse>()
            .await
            .map_err(|err| map_json_error(&url, status_code, self.timeout, &err))?;
        Ok(HealthzReply {
            url,
            status_code,
            body,
        })
    }

    /// Fetches `GET /healthz` and validates that the broker is healthy.
    pub async fn probe_healthz(&self) -> Result<HealthzReply, BrokerClientError> {
        self.healthz().await?.into_healthy()
    }

    /// Connects to `http://<bind_addr>` with `timeout` and validates `GET /healthz`.
    pub async fn probe_socket_healthz(
        bind_addr: SocketAddr,
        timeout: Duration,
    ) -> Result<HealthzReply, BrokerClientError> {
        Self::from_socket_addr(bind_addr, timeout)?
            .probe_healthz()
            .await
    }

    /// Sends an unauthenticated `POST /query` for metadata views (`sessions`, `threads`,
    /// `summary`, or `messages` with `include_body: false`).
    pub async fn query(
        &self,
        query: &Query,
    ) -> Result<BrokerResponse<CommandEnvelope<QueryResponse>>, BrokerClientError> {
        self.query_with_auth(query, None, None).await
    }

    /// Sends `POST /query` with optional `X-Agentelegraph-Session-Id` and
    /// `X-Agentelegraph-Session-Secret` headers (required when requesting message bodies,
    /// and enabling `exclude_self` plus piggybacked `caller_awareness` on any view).
    pub async fn query_with_auth(
        &self,
        query: &Query,
        session_id: Option<&str>,
        session_secret: Option<&str>,
    ) -> Result<BrokerResponse<CommandEnvelope<QueryResponse>>, BrokerClientError> {
        let url = format!("{}/query", self.base_url);
        let req = apply_session_auth_headers(
            self.client.post(&url).timeout(self.timeout).json(query),
            session_id,
            session_secret,
        );
        let resp = req
            .send()
            .await
            .map_err(|err| map_send_error(&url, self.timeout, &err))?;
        decode_broker_response(url, self.timeout, resp).await
    }

    /// Sends `POST /sessions/register` with bounded loopback connect (`<= 500 ms`) and total
    /// (`<= 2 s`) timeouts so hook callers degrade cleanly when the broker is down or stalled.
    pub async fn register_session(
        &self,
        params: &RegisterParams,
    ) -> Result<BrokerResponse<RegisterResponse>, BrokerClientError> {
        let url = format!("{}/sessions/register", self.base_url);
        let request_timeout = self.timeout.min(DEFAULT_REGISTER_TIMEOUT);
        let resp = self
            .client
            .post(&url)
            .timeout(request_timeout)
            .json(params)
            .send()
            .await
            .map_err(|err| map_send_error(&url, request_timeout, &err))?;
        decode_broker_response(url, request_timeout, resp).await
    }

    /// Fetches `GET /messages/{id}` authenticated via `X-Agentelegraph-Session-Id` and
    /// `X-Agentelegraph-Session-Secret` HTTP headers.
    pub async fn get_message(
        &self,
        session_id: Option<&str>,
        session_secret: Option<&str>,
        message_id: i64,
    ) -> Result<BrokerResponse<MessageStatusResponse>, BrokerClientError> {
        let url = format!("{}/messages/{message_id}", self.base_url);
        let req = apply_session_auth_headers(
            self.client.get(&url).timeout(self.timeout),
            session_id,
            session_secret,
        );
        let resp = req
            .send()
            .await
            .map_err(|err| map_send_error(&url, self.timeout, &err))?;
        decode_broker_response(url, self.timeout, resp).await
    }

    /// Sends `POST /messages/{id}/status` to update recipient acknowledgment progress.
    pub async fn ack_message(
        &self,
        params: &AckMessageParams,
    ) -> Result<BrokerResponse<AckMessageResponse>, BrokerClientError> {
        let url = format!("{}/messages/{}/status", self.base_url, params.message_id);
        let payload = UpdateMessageStatusRequest {
            status: params.status,
            note: params.note.clone(),
            session_id: params.session_id.clone(),
            session_secret: params.session_secret.clone(),
        };
        let resp = self
            .client
            .post(&url)
            .timeout(self.timeout)
            .json(&payload)
            .send()
            .await
            .map_err(|err| map_send_error(&url, self.timeout, &err))?;
        decode_broker_response(url, self.timeout, resp).await
    }

    /// Sends `POST /messages/send` (supporting single-recipient, `to_filter`, `dry_run`,
    /// and bounded synchronous `wait_reply_seconds`).
    pub async fn send_message(
        &self,
        params: &SendMessageParams,
    ) -> Result<BrokerResponse<SendMessageResponse>, BrokerClientError> {
        let url = format!("{}/messages/send", self.base_url);
        let request_timeout = match params.wait_reply_seconds.filter(|&secs| secs > 0) {
            Some(secs) => self
                .timeout
                .max(Duration::from_secs(secs.saturating_add(5))),
            None => self.timeout,
        };
        let resp = self
            .client
            .post(&url)
            .timeout(request_timeout)
            .json(params)
            .send()
            .await
            .map_err(|err| map_send_error(&url, request_timeout, &err))?;
        decode_broker_response(url, request_timeout, resp).await
    }

    /// Sends `POST /messages/wait` for non-blocking drain (`0`), bounded wait (`> 0`),
    /// or indefinite blocking wait (`-1` / `None`).
    pub async fn wait_for_message(
        &self,
        params: &WaitForMessageParams,
    ) -> Result<BrokerResponse<WaitForMessageResponse>, BrokerClientError> {
        let url = format!("{}/messages/wait", self.base_url);
        let request_timeout = match params.timeout_seconds {
            Some(0) => Some(self.timeout),
            Some(secs) if secs > 0 => {
                let wait_secs = u64::try_from(secs).unwrap_or(0);
                Some(
                    self.timeout
                        .max(Duration::from_secs(wait_secs.saturating_add(5))),
                )
            }
            Some(_) | None => None,
        };
        let mut req = self.client.post(&url).json(params);
        if let Some(timeout) = request_timeout {
            req = req.timeout(timeout);
        }
        let reported_timeout = request_timeout.unwrap_or(self.timeout);
        let resp = req
            .send()
            .await
            .map_err(|err| map_send_error(&url, reported_timeout, &err))?;
        decode_broker_response(url, reported_timeout, resp).await
    }

    /// Sends `POST /messages/revoke` to revoke an unread message sent by the caller.
    pub async fn revoke_message(
        &self,
        params: &RevokeMessageParams,
    ) -> Result<BrokerResponse<RevokeMessageResponse>, BrokerClientError> {
        let url = format!("{}/messages/revoke", self.base_url);
        let resp = self
            .client
            .post(&url)
            .timeout(self.timeout)
            .json(params)
            .send()
            .await
            .map_err(|err| map_send_error(&url, self.timeout, &err))?;
        decode_broker_response(url, self.timeout, resp).await
    }

    /// Sends `POST /waiters/cancel` for `target`.
    pub async fn cancel_waiters(
        &self,
        target: &CancelTarget,
    ) -> Result<BrokerResponse<CancelWaitersResponse>, BrokerClientError> {
        let payload = CancelWaitersRequest::from(target);
        self.send_cancel_waiters(&payload).await
    }

    /// Sends a scoped `POST /waiters/cancel` with `clean_exit: true` for `session_id`
    /// so its parked waiter is cancelled and the session becomes immediately reclaimable.
    pub async fn cancel_waiters_on_exit(
        &self,
        session_id: &SessionId,
    ) -> Result<BrokerResponse<CancelWaitersResponse>, BrokerClientError> {
        let payload = CancelWaitersRequest::for_session_exit(session_id);
        self.send_cancel_waiters(&payload).await
    }

    async fn send_cancel_waiters(
        &self,
        payload: &CancelWaitersRequest,
    ) -> Result<BrokerResponse<CancelWaitersResponse>, BrokerClientError> {
        let url = format!("{}/waiters/cancel", self.base_url);
        let resp = self
            .client
            .post(&url)
            .timeout(self.timeout)
            .json(payload)
            .send()
            .await
            .map_err(|err| map_send_error(&url, self.timeout, &err))?;
        decode_broker_response(url, self.timeout, resp).await
    }

    /// Polls `GET /healthz` every 100ms until the broker reports healthy or `timeout` elapses.
    pub async fn wait_for_healthz(
        &self,
        timeout: Duration,
    ) -> Result<HealthResponse, BrokerClientError> {
        let url = format!("{}/healthz", self.base_url);
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(reply) = self.healthz().await
                && reply.is_healthy()
            {
                return Ok(reply.body);
            }
            if Instant::now() >= deadline {
                return Err(BrokerClientError::StartupTimedOut {
                    url,
                    timeout_ms: duration_to_ms(timeout),
                });
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

fn apply_session_auth_headers(
    mut req: reqwest::RequestBuilder,
    session_id: Option<&str>,
    session_secret: Option<&str>,
) -> reqwest::RequestBuilder {
    if let Some(id) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(HEADER_SESSION_ID, id);
    }
    if let Some(secret) = session_secret.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(HEADER_SESSION_SECRET, secret);
    }
    req
}

async fn decode_broker_response<T: DeserializeOwned>(
    url: String,
    timeout: Duration,
    resp: reqwest::Response,
) -> Result<BrokerResponse<T>, BrokerClientError> {
    let status = resp.status();
    let status_code = status.as_u16();
    let body = if status.is_success() {
        let parsed = resp
            .json::<T>()
            .await
            .map_err(|err| map_json_error(&url, status_code, timeout, &err))?;
        Ok(parsed)
    } else {
        let parsed = resp
            .json::<ApiErrorResponse>()
            .await
            .map_err(|err| map_json_error(&url, status_code, timeout, &err))?;
        Err(parsed)
    };
    Ok(BrokerResponse {
        url,
        status_code,
        body,
    })
}

fn map_send_error(url: &str, timeout: Duration, err: &reqwest::Error) -> BrokerClientError {
    if err.is_timeout() {
        BrokerClientError::TimedOut {
            url: url.to_owned(),
            timeout_ms: duration_to_ms(timeout),
        }
    } else {
        BrokerClientError::Unreachable {
            url: url.to_owned(),
            message: err.to_string(),
        }
    }
}

fn map_json_error(
    url: &str,
    status_code: u16,
    timeout: Duration,
    err: &reqwest::Error,
) -> BrokerClientError {
    if err.is_timeout() {
        BrokerClientError::TimedOut {
            url: url.to_owned(),
            timeout_ms: duration_to_ms(timeout),
        }
    } else {
        BrokerClientError::InvalidJson {
            url: url.to_owned(),
            status_code,
            message: err.to_string(),
        }
    }
}

fn duration_to_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use tokio::net::TcpListener;

    use crate::broker::BrokerService;
    use crate::config::{FlagOverrides, load_config};
    use crate::core::SessionId;
    use crate::protocol::mcp::RegisterParams;
    use crate::server::build_router;
    use crate::storage::InMemoryStore;
    use crate::storage::sqlite::SqliteStore;

    use super::*;

    #[tokio::test]
    async fn broker_client_round_trips_healthz_query_and_cancel_waiters() {
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(SqliteStore::open_in_memory().unwrap()),
            config.sessions.clone(),
            config.display.clone(),
        );
        broker
            .register(
                RegisterParams {
                    session_id: Some("agy-client".to_owned()),
                    vendor: "antigravity".to_owned(),
                    workspace: "/repo".to_owned(),
                    description: Some("client test".to_owned()),
                    supports_claude_channel: Some(false),
                    session_secret: None,
                    mode: None,
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, DEFAULT_CLIENT_TIMEOUT).unwrap();

        let health = client
            .wait_for_healthz(Duration::from_secs(2))
            .await
            .unwrap();
        assert!(health.is_ok());
        assert_eq!(health.active_sessions, Some(1));

        let query_resp = client.query(&Query::default()).await.unwrap();
        assert!(query_resp.is_success());
        let QueryResponse::Sessions(sessions) = query_resp.body.unwrap().data else {
            panic!("expected sessions query view");
        };
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id.as_str(), "agy-client");
        assert_eq!(sessions[0].vendor.as_label(), "antigravity");

        // Superseded legacy read routes return 404 Not Found.
        let raw_http = reqwest::Client::builder().no_proxy().build().unwrap();
        for retired_path in ["/sessions", "/messages", "/activity"] {
            let status = raw_http
                .get(format!("http://{addr}{retired_path}"))
                .send()
                .await
                .unwrap()
                .status();
            assert_eq!(
                status,
                reqwest::StatusCode::NOT_FOUND,
                "expected 404 for retired GET {retired_path}"
            );
        }

        let cancel_one = client
            .cancel_waiters(&CancelTarget::Session(
                SessionId::parse("agy-client").unwrap(),
            ))
            .await
            .unwrap();
        assert!(cancel_one.is_success());
        assert_eq!(cancel_one.body.unwrap().cancelled, 0);

        let cancel_all = client.cancel_waiters(&CancelTarget::All).await.unwrap();
        assert!(cancel_all.is_success());
        assert_eq!(cancel_all.body.unwrap().cancelled, 0);

        server.abort();
    }

    #[test]
    fn healthz_reply_into_healthy_accepts_ok_and_rejects_unhealthy() {
        let ok = HealthzReply {
            url: "http://127.0.0.1:7337/healthz".to_owned(),
            status_code: 200,
            body: HealthResponse::ok("0.1.0", 1, 0, 0, 0),
        };
        assert!(ok.into_healthy().is_ok());

        let degraded = HealthzReply {
            url: "http://127.0.0.1:7337/healthz".to_owned(),
            status_code: 503,
            body: HealthResponse::degraded("sqlite busy"),
        };
        assert_eq!(
            degraded.into_healthy(),
            Err(BrokerClientError::Unhealthy {
                url: "http://127.0.0.1:7337/healthz".to_owned(),
                status_code: 503,
                detail: "sqlite busy".to_owned(),
            })
        );

        let non_ok_200 = HealthzReply {
            url: "http://127.0.0.1:7337/healthz".to_owned(),
            status_code: 200,
            body: HealthResponse {
                status: "starting".to_owned(),
                version: None,
                active_sessions: None,
                pending_messages: None,
                channel_subscribers: None,
                mcp_tools_listed_count: None,
                error: None,
            },
        };
        assert_eq!(
            non_ok_200.into_healthy(),
            Err(BrokerClientError::Unhealthy {
                url: "http://127.0.0.1:7337/healthz".to_owned(),
                status_code: 200,
                detail: "starting".to_owned(),
            })
        );

        let empty_status = HealthzReply {
            url: "http://127.0.0.1:7337/healthz".to_owned(),
            status_code: 503,
            body: HealthResponse {
                status: String::new(),
                version: None,
                active_sessions: None,
                pending_messages: None,
                channel_subscribers: None,
                mcp_tools_listed_count: None,
                error: None,
            },
        };
        assert_eq!(
            empty_status.into_healthy(),
            Err(BrokerClientError::Unhealthy {
                url: "http://127.0.0.1:7337/healthz".to_owned(),
                status_code: 503,
                detail: "unhealthy".to_owned(),
            })
        );
    }

    #[tokio::test]
    async fn probe_healthz_succeeds_against_healthy_server() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::get;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/healthz",
            get(|| async {
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({ "status": "ok" })),
                )
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let resp = BrokerClient::probe_socket_healthz(addr, Duration::from_millis(300))
            .await
            .unwrap();
        assert_eq!(resp.status_code, 200);
        assert!(resp.is_healthy());

        server.abort();
    }

    #[tokio::test]
    async fn probe_healthz_fails_fast_when_port_is_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let err = BrokerClient::probe_socket_healthz(addr, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert!(matches!(err, BrokerClientError::Unreachable { .. }));
    }

    #[tokio::test]
    async fn probe_healthz_returns_unhealthy_on_503() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::get;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/healthz",
            get(|| async {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    axum::Json(serde_json::json!({ "status": "error", "error": "db locked" })),
                )
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let err = BrokerClient::probe_socket_healthz(addr, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            BrokerClientError::Unhealthy {
                url: format!("http://{addr}/healthz"),
                status_code: 503,
                detail: "db locked".to_owned(),
            }
        );

        server.abort();
    }

    #[tokio::test]
    async fn probe_healthz_returns_unhealthy_on_non_ok_200() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::get;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/healthz",
            get(|| async {
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({ "status": "starting" })),
                )
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let err = BrokerClient::probe_socket_healthz(addr, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            BrokerClientError::Unhealthy {
                url: format!("http://{addr}/healthz"),
                status_code: 200,
                detail: "starting".to_owned(),
            }
        );

        server.abort();
    }

    #[tokio::test]
    async fn probe_healthz_times_out_when_server_stalls() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::get;
        use std::sync::Mutex;
        use tokio::sync::oneshot;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (entered_tx, entered_rx) = oneshot::channel::<()>();
        let entered_tx = std::sync::Arc::new(Mutex::new(Some(entered_tx)));
        let app = Router::new().route(
            "/healthz",
            get(move || {
                let entered_tx = std::sync::Arc::clone(&entered_tx);
                async move {
                    if let Some(tx) = entered_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    (
                        StatusCode::OK,
                        axum::Json(serde_json::json!({ "status": "ok" })),
                    )
                }
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let probe = tokio::spawn(async move {
            BrokerClient::probe_socket_healthz(addr, Duration::from_millis(120)).await
        });
        entered_rx.await.unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(125)).await;

        let err = probe.await.unwrap().unwrap_err();
        assert_eq!(
            err,
            BrokerClientError::TimedOut {
                url: format!("http://{addr}/healthz"),
                timeout_ms: 120,
            }
        );

        server.abort();
    }

    #[tokio::test]
    async fn register_session_round_trips_create_refresh_conflict_forbidden_and_bad_request() {
        use crate::core::RegisterMode;

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, DEFAULT_REGISTER_TIMEOUT).unwrap();

        // 1. Create a new session via POST /sessions/register.
        let create_params = RegisterParams {
            session_id: Some("agy-http".to_owned()),
            vendor: "antigravity".to_owned(),
            workspace: "/repo".to_owned(),
            description: Some("pre-registered".to_owned()),
            supports_claude_channel: Some(false),
            session_secret: None,
            mode: Some(RegisterMode::OnDemand),
            include_recent_messages: None,
            ..RegisterParams::default()
        };
        let created_resp = client.register_session(&create_params).await.unwrap();
        assert_eq!(created_resp.status_code, 200);
        let created_body = created_resp.body.unwrap();
        assert!(created_body.created);
        assert_eq!(created_body.session.session_id.as_str(), "agy-http");
        assert_eq!(created_body.mode, RegisterMode::OnDemand);
        assert!(!created_body.session_secret.is_empty());
        assert_eq!(created_body.unread_count, 0);
        assert_eq!(created_body.active_peers.len(), 1);
        assert!(!created_body.echo_rendered);
        assert!(!created_body.echo_inbound_rendered);
        assert_eq!(created_body.rendered, None);

        // 2. Duplicate registration without session_secret returns 409 Conflict.
        let conflict_resp = client.register_session(&create_params).await.unwrap();
        assert_eq!(conflict_resp.status_code, 409);
        assert!(conflict_resp.body.is_err());

        // 3. Duplicate registration with wrong session_secret returns 403 Forbidden.
        let wrong_secret_params = RegisterParams {
            session_secret: Some("wrong-secret".to_owned()),
            ..create_params.clone()
        };
        let forbidden_resp = client.register_session(&wrong_secret_params).await.unwrap();
        assert_eq!(forbidden_resp.status_code, 403);
        assert!(forbidden_resp.body.is_err());

        // 4. Refresh with matching session_secret returns 200 OK with created: false.
        let refresh_params = RegisterParams {
            description: Some("refreshed".to_owned()),
            session_secret: Some(created_body.session_secret.clone()),
            mode: Some(RegisterMode::Listen),
            ..create_params.clone()
        };
        let refreshed_resp = client.register_session(&refresh_params).await.unwrap();
        assert_eq!(refreshed_resp.status_code, 200);
        let refreshed_body = refreshed_resp.body.unwrap();
        assert!(!refreshed_body.created);
        assert_eq!(refreshed_body.session_secret, created_body.session_secret);
        assert_eq!(refreshed_body.mode, RegisterMode::Listen);
        assert_eq!(
            refreshed_body.session.description.as_deref(),
            Some("refreshed")
        );

        // 5. Invalid domain payload (empty workspace) returns 400 Bad Request with ApiErrorResponse.
        let invalid_params = RegisterParams {
            session_id: Some("agy-bad".to_owned()),
            vendor: "antigravity".to_owned(),
            workspace: "   ".to_owned(),
            description: None,
            supports_claude_channel: None,
            session_secret: None,
            mode: None,
            include_recent_messages: None,
            ..RegisterParams::default()
        };
        let bad_resp = client.register_session(&invalid_params).await.unwrap();
        assert_eq!(bad_resp.status_code, 400);
        let err_body = bad_resp.body.unwrap_err();
        assert!(
            err_body.error.contains("workspace"),
            "expected workspace error, got: {}",
            err_body.error
        );

        server.abort();
    }

    #[tokio::test]
    async fn register_session_fails_fast_when_port_is_closed_and_times_out_when_stalled() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::post;

        let params = RegisterParams {
            session_id: Some("agy-timeout".to_owned()),
            vendor: "antigravity".to_owned(),
            workspace: "/repo".to_owned(),
            description: None,
            supports_claude_channel: None,
            session_secret: None,
            mode: None,
            include_recent_messages: None,
            ..RegisterParams::default()
        };

        // 1. Closed port returns Unreachable immediately.
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let closed_client =
            BrokerClient::from_socket_addr(closed_addr, DEFAULT_REGISTER_TIMEOUT).unwrap();
        let unreachable = closed_client.register_session(&params).await.unwrap_err();
        assert!(matches!(unreachable, BrokerClientError::Unreachable { .. }));
        assert!(unreachable.is_connectivity_error());

        // 2. Stalled server returns TimedOut within the bounded request timeout.
        let stalled_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled_addr = stalled_listener.local_addr().unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let entered_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(entered_tx)));
        let app = Router::new().route(
            "/sessions/register",
            post(move || {
                let entered_tx = std::sync::Arc::clone(&entered_tx);
                async move {
                    if let Some(tx) = entered_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    (StatusCode::OK, axum::Json(serde_json::json!({})))
                }
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(stalled_listener, app).await;
        });

        let fast_client =
            BrokerClient::from_socket_addr(stalled_addr, Duration::from_millis(120)).unwrap();
        let req = tokio::spawn(async move { fast_client.register_session(&params).await });
        entered_rx.await.unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_millis(125)).await;

        let timed_out = req.await.unwrap().unwrap_err();
        assert_eq!(
            timed_out,
            BrokerClientError::TimedOut {
                url: format!("http://{stalled_addr}/sessions/register"),
                timeout_ms: 120,
            }
        );

        server.abort();
    }

    #[tokio::test]
    async fn message_http_endpoints_round_trip_send_wait_revoke_filter_and_sync_reply() {
        use crate::core::{ClientVendor, RegisterMode, SessionFilter};

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker.clone(), &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, DEFAULT_CLIENT_TIMEOUT).unwrap();

        // Register two peers: alice (claude-code) and bob (codex).
        let alice = client
            .register_session(&RegisterParams {
                session_id: Some("alice".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap();
        let bob = client
            .register_session(&RegisterParams {
                session_id: Some("bob".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap();

        // 1. Auth error checks on /messages/send (401 without secret, 403 with wrong secret).
        let unauth_resp = client
            .send_message(&SendMessageParams {
                from_session: Some("alice".to_owned()),
                to_session: Some("bob".to_owned()),
                body: "nope".to_owned(),
                ..SendMessageParams::default()
            })
            .await
            .unwrap();
        assert_eq!(unauth_resp.status_code, 401);

        let wrong_secret_resp = client
            .send_message(&SendMessageParams {
                from_session: Some("alice".to_owned()),
                to_session: Some("bob".to_owned()),
                body: "nope".to_owned(),
                session_secret: Some("bad-secret".to_owned()),
                ..SendMessageParams::default()
            })
            .await
            .unwrap();
        assert_eq!(wrong_secret_resp.status_code, 403);

        // 2. Filtered dry_run send matches bob without enqueueing.
        let dry_resp = client
            .send_message(&SendMessageParams {
                from_session: Some("alice".to_owned()),
                to_filter: Some(SessionFilter {
                    vendor: vec![ClientVendor::parse("codex").unwrap()],
                    ..SessionFilter::default()
                }),
                max_recipients: Some(2),
                dry_run: true,
                body: "preview".to_owned(),
                session_secret: Some(alice.session_secret.clone()),
                ..SendMessageParams::default()
            })
            .await
            .unwrap();
        assert_eq!(dry_resp.status_code, 200);
        let dry_body = dry_resp.body.unwrap();
        assert!(dry_body.dry_run);
        assert_eq!(
            dry_body.matched_sessions.unwrap(),
            vec![SessionId::parse("bob").unwrap()]
        );

        // 3. Direct send + revoke while unread -> 200 OK, second revoke -> 409 Conflict.
        let sent_to_revoke = client
            .send_message(&SendMessageParams {
                from_session: Some("alice".to_owned()),
                to_session: Some("bob".to_owned()),
                body: "mistake".to_owned(),
                session_secret: Some(alice.session_secret.clone()),
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap();
        let msg_id = sent_to_revoke.message.unwrap().id.as_i64();

        let revoked = client
            .revoke_message(&RevokeMessageParams {
                message_id: msg_id,
                from_session: Some("alice".to_owned()),
                session_secret: Some(alice.session_secret.clone()),
            })
            .await
            .unwrap();
        assert_eq!(revoked.status_code, 200);

        let revoked_again = client
            .revoke_message(&RevokeMessageParams {
                message_id: msg_id,
                from_session: Some("alice".to_owned()),
                session_secret: Some(alice.session_secret.clone()),
            })
            .await
            .unwrap();
        assert_eq!(revoked_again.status_code, 409);

        // 4. Synchronous send with wait_reply_seconds receives bob's correlated reply.
        let reply_client = client.clone();
        let bob_secret = bob.session_secret.clone();
        let responder = tokio::spawn(async move {
            let drained = reply_client
                .wait_for_message(&WaitForMessageParams {
                    session_id: Some("bob".to_owned()),
                    timeout_seconds: Some(5),
                    session_secret: Some(bob_secret.clone()),
                    ..WaitForMessageParams::default()
                })
                .await
                .unwrap()
                .body
                .unwrap();
            assert_eq!(drained.messages.len(), 1);
            let _ = reply_client
                .send_message(&SendMessageParams {
                    from_session: Some("bob".to_owned()),
                    to_session: Some("alice".to_owned()),
                    thread_id: Some("Sync check".to_owned()),
                    body: "42".to_owned(),
                    session_secret: Some(bob_secret),
                    ..SendMessageParams::default()
                })
                .await
                .unwrap();
        });

        let ask_resp = client
            .send_message(&SendMessageParams {
                from_session: Some("alice".to_owned()),
                to_session: Some("bob".to_owned()),
                thread_id: Some("Sync check".to_owned()),
                body: "answer?".to_owned(),
                session_secret: Some(alice.session_secret.clone()),
                wait_reply_seconds: Some(5),
                ..SendMessageParams::default()
            })
            .await
            .unwrap();
        assert_eq!(ask_resp.status_code, 200);
        let ask_body = ask_resp.body.unwrap();
        assert!(!ask_body.reply_timed_out);
        let reply = ask_body.reply.expect("expected correlated reply");
        assert_eq!(reply.from_session.as_str(), "bob");
        assert_eq!(reply.body.as_deref(), Some("42"));
        responder.await.unwrap();

        // 5. Dropping an in-flight POST /messages/wait request cancels its parked waiter.
        let wait_client = client.clone();
        let alice_secret = alice.session_secret.clone();
        let wait_task = tokio::spawn(async move {
            let _ = wait_client
                .wait_for_message(&WaitForMessageParams {
                    session_id: Some("alice".to_owned()),
                    timeout_seconds: Some(-1),
                    session_secret: Some(alice_secret),
                    ..WaitForMessageParams::default()
                })
                .await;
        });

        let alice_id = SessionId::parse("alice").unwrap();
        for _ in 0..50 {
            if broker.has_active_listener(&alice_id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(broker.has_active_listener(&alice_id));

        wait_task.abort();
        for _ in 0..50 {
            if !broker.has_active_listener(&alice_id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            !broker.has_active_listener(&alice_id),
            "dropping HTTP /messages/wait request must cancel the parked waiter"
        );

        server.abort();
    }

    #[tokio::test]
    async fn query_messages_http_enforces_header_auth_peer_and_since_id_filters() {
        use crate::core::{MessageFilter, QuerySort, RegisterMode};

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(SqliteStore::open_in_memory().unwrap()),
            config.sessions.clone(),
            config.display.clone(),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, DEFAULT_CLIENT_TIMEOUT).unwrap();
        let reg = |id: &str| {
            let client = client.clone();
            let id = id.to_owned();
            async move {
                client
                    .register_session(&RegisterParams {
                        session_id: Some(id),
                        vendor: "codex".to_owned(),
                        workspace: "/repo".to_owned(),
                        description: None,
                        supports_claude_channel: Some(false),
                        session_secret: None,
                        mode: Some(RegisterMode::Listen),
                        include_recent_messages: None,
                        ..RegisterParams::default()
                    })
                    .await
                    .unwrap()
                    .body
                    .unwrap()
            }
        };

        let hank = reg("hank").await;
        let agnes = reg("agnes").await;
        let eve = reg("eve").await;

        let m1 = client
            .send_message(&SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                thread_id: Some("Deploy".to_owned()),
                body: "hello agnes".to_owned(),
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap()
            .message
            .unwrap();
        let m2 = client
            .send_message(&SendMessageParams {
                from_session: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
                to_session: Some("hank".to_owned()),
                thread_id: Some("Deploy".to_owned()),
                body: "hi hank".to_owned(),
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap()
            .message
            .unwrap();

        let all_messages_query = Query::messages(MessageFilter::default());

        // 1. Missing headers -> 401 Unauthorized.
        let no_headers = client
            .query_with_auth(&all_messages_query, None, None)
            .await
            .unwrap();
        assert_eq!(no_headers.status_code, 401);

        let missing_secret = client
            .query_with_auth(&all_messages_query, Some("hank"), None)
            .await
            .unwrap();
        assert_eq!(missing_secret.status_code, 401);

        // 2. Wrong secret -> 401 Unauthorized.
        let wrong_secret = client
            .query_with_auth(&all_messages_query, Some("hank"), Some("wrong-secret"))
            .await
            .unwrap();
        assert_eq!(wrong_secret.status_code, 401);

        // 3. Query-string secret rejected (401 without headers, 400 with headers).
        let raw_http = reqwest::Client::builder().no_proxy().build().unwrap();
        let qs_no_hdr = raw_http
            .post(format!(
                "http://{addr}/query?session_id=hank&session_secret={}",
                hank.session_secret
            ))
            .json(&all_messages_query)
            .send()
            .await
            .unwrap();
        assert_eq!(qs_no_hdr.status(), reqwest::StatusCode::UNAUTHORIZED);

        let qs_with_hdr = raw_http
            .post(format!(
                "http://{addr}/query?session_secret={}",
                hank.session_secret
            ))
            .header(HEADER_SESSION_ID, "hank")
            .header(HEADER_SESSION_SECRET, &hank.session_secret)
            .json(&all_messages_query)
            .send()
            .await
            .unwrap();
        assert_eq!(qs_with_hdr.status(), reqwest::StatusCode::BAD_REQUEST);

        // 4. Authorized hank query with peer + thread_id returns both messages ordered id ASC.
        let mut peer_query = Query::messages(MessageFilter {
            peer: Some("agnes".to_owned()),
            thread_id: Some("Deploy".to_owned()),
            ..MessageFilter::default()
        });
        peer_query.sort = Some(QuerySort::CreatedAsc);
        peer_query.limit = Some(10);
        let hank_hist = client
            .query_with_auth(&peer_query, Some("hank"), Some(&hank.session_secret))
            .await
            .unwrap();
        assert_eq!(hank_hist.status_code, 200);
        let QueryResponse::Messages(msgs) = hank_hist.body.unwrap().data else {
            panic!("expected messages view");
        };
        assert_eq!(
            msgs.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m1.id, m2.id]
        );

        // 5. since_id pagination returns only m2.
        let mut since_query = Query::messages(MessageFilter {
            since_id: Some(m1.id),
            ..MessageFilter::default()
        });
        since_query.sort = Some(QuerySort::CreatedAsc);
        let since_resp = client
            .query_with_auth(&since_query, Some("hank"), Some(&hank.session_secret))
            .await
            .unwrap();
        assert_eq!(since_resp.status_code, 200);
        let QueryResponse::Messages(since_msgs) = since_resp.body.unwrap().data else {
            panic!("expected messages view");
        };
        assert_eq!(since_msgs.len(), 1);
        assert_eq!(since_msgs[0].id, m2.id);

        // 6. Third-party eve cannot see hank <-> agnes messages.
        let eve_query = Query::messages(MessageFilter {
            peer: Some("agnes".to_owned()),
            ..MessageFilter::default()
        });
        let eve_resp = client
            .query_with_auth(&eve_query, Some("eve"), Some(&eve.session_secret))
            .await
            .unwrap();
        assert_eq!(eve_resp.status_code, 200);
        let QueryResponse::Messages(eve_msgs) = eve_resp.body.unwrap().data else {
            panic!("expected messages view");
        };
        assert!(eve_msgs.is_empty());

        server.abort();
    }

    #[tokio::test]
    async fn ack_message_and_get_message_round_trip_with_auth_and_conflict_checks() {
        use crate::core::{AckState, AckStatus};

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
            config.sessions.clone(),
            config.display.clone(),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, DEFAULT_CLIENT_TIMEOUT).unwrap();

        let register = |id: &str| {
            let client = client.clone();
            let id = id.to_owned();
            async move {
                client
                    .register_session(&RegisterParams {
                        session_id: Some(id),
                        vendor: "codex".to_owned(),
                        workspace: "/repo".to_owned(),
                        description: None,
                        supports_claude_channel: Some(false),
                        session_secret: None,
                        mode: None,
                        include_recent_messages: None,
                        ..RegisterParams::default()
                    })
                    .await
                    .unwrap()
                    .body
                    .unwrap()
            }
        };

        let hank = register("hank").await;
        let agnes = register("agnes").await;
        let eve = register("eve").await;

        let msg = client
            .send_message(&SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                body: "please review".to_owned(),
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap()
            .message
            .unwrap();

        // Unauthenticated GET /messages/{id} -> 401.
        let unauth = client
            .get_message(None, None, msg.id.as_i64())
            .await
            .unwrap();
        assert_eq!(unauth.status_code, 401);

        // Third-party eve GET /messages/{id} -> 403.
        let eve_get = client
            .get_message(Some("eve"), Some(&eve.session_secret), msg.id.as_i64())
            .await
            .unwrap();
        assert_eq!(eve_get.status_code, 403);

        // Sender hank cannot ack own message -> 403.
        let sender_ack = client
            .ack_message(&AckMessageParams {
                message_id: msg.id.as_i64(),
                status: AckStatus::Accepted,
                note: None,
                session_id: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
            })
            .await
            .unwrap();
        assert_eq!(sender_ack.status_code, 403);

        // Recipient agnes acks accepted -> finished with note.
        let accepted = client
            .ack_message(&AckMessageParams {
                message_id: msg.id.as_i64(),
                status: AckStatus::Accepted,
                note: Some("queued".to_owned()),
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
            })
            .await
            .unwrap();
        assert_eq!(accepted.status_code, 200);
        let accepted_msg = accepted.body.unwrap().message;
        assert_eq!(accepted_msg.ack_state, AckState::Accepted);
        assert_eq!(accepted_msg.ack_note.as_deref(), Some("queued"));

        let finished = client
            .ack_message(&AckMessageParams {
                message_id: msg.id.as_i64(),
                status: AckStatus::Finished,
                note: Some("done".to_owned()),
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
            })
            .await
            .unwrap();
        assert_eq!(finished.status_code, 200);
        assert_eq!(finished.body.unwrap().message.ack_state, AckState::Finished);

        // Further transition after terminal finished -> 409 Conflict.
        let conflict = client
            .ack_message(&AckMessageParams {
                message_id: msg.id.as_i64(),
                status: AckStatus::Started,
                note: None,
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
            })
            .await
            .unwrap();
        assert_eq!(conflict.status_code, 409);

        // Sender hank inspects final status via GET /messages/{id}.
        let inspected = client
            .get_message(Some("hank"), Some(&hank.session_secret), msg.id.as_i64())
            .await
            .unwrap();
        assert_eq!(inspected.status_code, 200);
        let inspected_msg = inspected.body.unwrap().message;
        assert_eq!(inspected_msg.ack_state, AckState::Finished);
        assert_eq!(inspected_msg.ack_note.as_deref(), Some("done"));
        assert!(inspected_msg.ack_updated_at_ms.is_some());

        server.abort();
    }

    #[tokio::test]
    async fn query_http_round_trips_all_views_awareness_exclude_self_and_non_destructive_peeks() {
        use std::sync::Arc;

        use crate::broker::{BrokerOptions, ManualClock};
        use crate::core::{
            DeliveryState, MessageFilter, QuerySort, QueryView, RecipientStatus, RegisterMode,
            SessionSelector, SummaryBucket, SummaryGroupBy,
        };
        use crate::storage::sqlite::SqliteStore;

        let clock = ManualClock::from_millis(1_000_000).unwrap();
        let mut config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        config.display.outbound_unread_footer = true;
        config.display.inbound_unread_footer = true;
        config.display.outbound_unread_min_age_seconds = 5;

        let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
            .with_clock(Arc::new(clock.clone()))
            .with_timing_dir(None);
        let broker =
            BrokerService::with_options(Box::new(SqliteStore::open_in_memory().unwrap()), options);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, DEFAULT_CLIENT_TIMEOUT).unwrap();
        let register = |id: &str, vendor: &str| {
            let client = client.clone();
            let id = id.to_owned();
            let vendor = vendor.to_owned();
            async move {
                client
                    .register_session(&RegisterParams {
                        session_id: Some(id),
                        vendor,
                        workspace: "/repo".to_owned(),
                        description: None,
                        supports_claude_channel: Some(false),
                        session_secret: None,
                        mode: Some(RegisterMode::Listen),
                        include_recent_messages: None,
                        ..RegisterParams::default()
                    })
                    .await
                    .unwrap()
                    .body
                    .unwrap()
            }
        };

        let hank = register("hank", "codex").await;
        let agnes = register("agnes", "claude-code").await;

        let m1 = client
            .send_message(&SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                thread_id: Some("Deploy".to_owned()),
                body: "SECRET_BODY_ONE".to_owned(),
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap()
            .message
            .unwrap();

        clock.advance_secs(10);

        // 1. Unauthenticated QueryView::Sessions omits caller_awareness and lists both sessions.
        let sessions_resp = client.query(&Query::default()).await.unwrap();
        assert_eq!(sessions_resp.status_code, 200);
        let sessions_env = sessions_resp.body.unwrap();
        assert_eq!(sessions_env.caller_awareness, None);
        let QueryResponse::Sessions(session_rows) = sessions_env.data else {
            panic!("expected Sessions response");
        };
        let session_ids: Vec<&str> = session_rows.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(session_ids, vec!["agnes", "hank"]);

        // 2. Authenticated QueryView::Sessions with exclude_self: true excludes hank and attaches caller_awareness.
        let auth_sessions_resp = client
            .query_with_auth(
                &Query::sessions(SessionSelector {
                    exclude_self: Some(true),
                    ..SessionSelector::default()
                }),
                Some("hank"),
                Some(&hank.session_secret),
            )
            .await
            .unwrap();
        assert_eq!(auth_sessions_resp.status_code, 200);
        let auth_sessions_env = auth_sessions_resp.body.unwrap();
        let awareness = auth_sessions_env
            .caller_awareness
            .expect("expected piggybacked caller_awareness for hank");
        assert_eq!(awareness.pending_outbound_total, 1);
        assert_eq!(awareness.pending_outbound.len(), 1);
        assert_eq!(awareness.pending_outbound[0].message_id, m1.id);
        assert_eq!(awareness.pending_outbound[0].to_session.as_str(), "agnes");
        assert_eq!(awareness.pending_outbound[0].age_seconds, 10);
        assert_eq!(awareness.pending_inbound_count, 0);
        let QueryResponse::Sessions(filtered_rows) = auth_sessions_env.data else {
            panic!("expected Sessions response");
        };
        assert_eq!(filtered_rows.len(), 1);
        assert_eq!(filtered_rows[0].session_id.as_str(), "agnes");
        assert_eq!(filtered_rows[0].status, RecipientStatus::Idle);

        // 3. Unauthenticated QueryView::Messages with include_body: false succeeds with body redacted.
        let meta_msgs_resp = client
            .query(&Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    state: vec![DeliveryState::Pending],
                    ..MessageFilter::default()
                }),
                sort: Some(QuerySort::CreatedAsc),
                include_body: false,
                ..Query::default()
            })
            .await
            .unwrap();
        assert_eq!(meta_msgs_resp.status_code, 200);
        let meta_env = meta_msgs_resp.body.unwrap();
        assert_eq!(meta_env.caller_awareness, None);
        let QueryResponse::Messages(meta_rows) = meta_env.data else {
            panic!("expected Messages response");
        };
        assert_eq!(meta_rows.len(), 1);
        assert_eq!(meta_rows[0].id, m1.id);
        assert_eq!(meta_rows[0].body, None);
        assert_eq!(meta_rows[0].state, DeliveryState::Pending);
        assert_eq!(meta_rows[0].delivered_at, None);

        // 4. Authenticated QueryView::Messages with include_body: true returns body and pending_inbound awareness for recipient.
        let body_msgs_resp = client
            .query_with_auth(
                &Query::messages(MessageFilter {
                    thread_id: Some("Deploy".to_owned()),
                    ..MessageFilter::default()
                }),
                Some("agnes"),
                Some(&agnes.session_secret),
            )
            .await
            .unwrap();
        assert_eq!(body_msgs_resp.status_code, 200);
        let body_env = body_msgs_resp.body.unwrap();
        let agnes_awareness = body_env
            .caller_awareness
            .expect("expected inbound awareness for agnes");
        assert_eq!(agnes_awareness.pending_inbound_count, 1);
        assert_eq!(agnes_awareness.pending_outbound_total, 0);
        let QueryResponse::Messages(body_rows) = body_env.data else {
            panic!("expected Messages response");
        };
        assert_eq!(body_rows.len(), 1);
        assert_eq!(body_rows[0].id, m1.id);
        assert_eq!(body_rows[0].body.as_deref(), Some("SECRET_BODY_ONE"));
        assert_eq!(body_rows[0].state, DeliveryState::Pending);
        assert_eq!(body_rows[0].delivered_at, None);

        // 5. Unauthenticated QueryView::Threads and QueryView::Summary.
        let threads_resp = client
            .query(&Query::threads(MessageFilter::default()))
            .await
            .unwrap();
        assert_eq!(threads_resp.status_code, 200);
        let QueryResponse::Threads(threads) = threads_resp.body.unwrap().data else {
            panic!("expected Threads response");
        };
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].thread_id.as_deref(), Some("Deploy"));
        assert_eq!(threads[0].pending_count, 1);

        let summary_resp = client
            .query(&Query::summary(SummaryGroupBy::CountsByState))
            .await
            .unwrap();
        assert_eq!(summary_resp.status_code, 200);
        let QueryResponse::Summary(buckets) = summary_resp.body.unwrap().data else {
            panic!("expected Summary response");
        };
        assert_eq!(
            buckets,
            vec![SummaryBucket {
                key: "pending".to_owned(),
                count: 1,
            }]
        );

        // 6. Non-destructive peek invariant: message stays pending with delivered_at == None
        //    and is still delivered when agnes drains via wait_for_message.
        let drained = client
            .wait_for_message(&WaitForMessageParams {
                session_id: Some("agnes".to_owned()),
                session_secret: Some(agnes.session_secret.clone()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap();
        assert_eq!(drained.messages.len(), 1);
        assert_eq!(drained.messages[0].id, m1.id);

        server.abort();
    }

    #[tokio::test]
    async fn query_http_enforces_validation_auth_headers_and_body_participant_scoping() {
        use std::sync::Arc;

        use crate::broker::{BrokerOptions, ManualClock};
        use crate::core::{MessageFilter, QueryView, RegisterMode, SummaryGroupBy, TimestampMs};
        use crate::storage::sqlite::SqliteStore;

        let clock = ManualClock::from_millis(2_000_000).unwrap();
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let options = BrokerOptions::new(config.sessions.clone(), config.display.clone())
            .with_clock(Arc::new(clock.clone()))
            .with_timing_dir(None);
        let broker =
            BrokerService::with_options(Box::new(SqliteStore::open_in_memory().unwrap()), options);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, DEFAULT_CLIENT_TIMEOUT).unwrap();
        let raw_http = reqwest::Client::builder().no_proxy().build().unwrap();
        let register = |id: &str| {
            let client = client.clone();
            let id = id.to_owned();
            async move {
                client
                    .register_session(&RegisterParams {
                        session_id: Some(id),
                        vendor: "codex".to_owned(),
                        workspace: "/repo".to_owned(),
                        description: None,
                        supports_claude_channel: Some(false),
                        session_secret: None,
                        mode: Some(RegisterMode::Listen),
                        include_recent_messages: None,
                        ..RegisterParams::default()
                    })
                    .await
                    .unwrap()
                    .body
                    .unwrap()
            }
        };

        let hank = register("hank").await;
        let agnes = register("agnes").await;
        let eve = register("eve").await;

        // Eve sends an older message, then hank sends a newer private message to agnes.
        let eve_msg = client
            .send_message(&SendMessageParams {
                from_session: Some("eve".to_owned()),
                session_secret: Some(eve.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                body: "EVE_TO_AGNES".to_owned(),
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap()
            .message
            .unwrap();

        clock.advance_secs(5);
        let _private_msg = client
            .send_message(&SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank.session_secret.clone()),
                to_session: Some("agnes".to_owned()),
                body: "HANK_AGNES_PRIVATE".to_owned(),
                ..SendMessageParams::default()
            })
            .await
            .unwrap()
            .body
            .unwrap()
            .message
            .unwrap();

        // 1. Malformed JSON -> 400 Bad Request with ApiErrorResponse.
        let malformed = raw_http
            .post(format!("http://{addr}/query"))
            .header("content-type", "application/json")
            .body("{not-json")
            .send()
            .await
            .unwrap();
        assert_eq!(malformed.status(), reqwest::StatusCode::BAD_REQUEST);
        let malformed_err: ApiErrorResponse = malformed.json().await.unwrap();
        assert!(malformed_err.error.contains("invalid request body"));

        // 2. Invalid Query bounds -> 400 Bad Request.
        let zero_limit = client
            .query(&Query {
                limit: Some(0),
                ..Query::default()
            })
            .await
            .unwrap();
        assert_eq!(zero_limit.status_code, 400);
        assert!(zero_limit.body.is_err());

        let bad_time = client
            .query(&Query {
                view: QueryView::Messages,
                messages: Some(MessageFilter {
                    created_after_ms: Some(TimestampMs::new(20_000).unwrap()),
                    created_before_ms: Some(TimestampMs::new(10_000).unwrap()),
                    ..MessageFilter::default()
                }),
                include_body: false,
                ..Query::default()
            })
            .await
            .unwrap();
        assert_eq!(bad_time.status_code, 400);
        assert!(bad_time.body.is_err());

        let bad_group_by = client
            .query(&Query {
                view: QueryView::Sessions,
                group_by: Some(SummaryGroupBy::CountsByVendor),
                ..Query::default()
            })
            .await
            .unwrap();
        assert_eq!(bad_group_by.status_code, 400);
        assert!(bad_group_by.body.is_err());

        // 3. Query-string secret rejected with 400 Bad Request.
        let qs_secret = raw_http
            .post(format!(
                "http://{addr}/query?session_secret={}",
                hank.session_secret
            ))
            .json(&Query::default())
            .send()
            .await
            .unwrap();
        assert_eq!(qs_secret.status(), reqwest::StatusCode::BAD_REQUEST);

        // 4. Auth checks: 401 on missing/incomplete/wrong credentials.
        let body_query = Query::messages(MessageFilter::default());
        let no_auth = client.query(&body_query).await.unwrap();
        assert_eq!(no_auth.status_code, 401);

        let missing_secret = client
            .query_with_auth(&body_query, Some("hank"), None)
            .await
            .unwrap();
        assert_eq!(missing_secret.status_code, 401);

        let wrong_secret = client
            .query_with_auth(&body_query, Some("hank"), Some("wrong-secret"))
            .await
            .unwrap();
        assert_eq!(wrong_secret.status_code, 401);

        // Incomplete or bad headers on metadata views are also rejected with 401.
        let meta_incomplete = client
            .query_with_auth(&Query::default(), Some("hank"), None)
            .await
            .unwrap();
        assert_eq!(meta_incomplete.status_code, 401);

        let meta_bad_secret = client
            .query_with_auth(&Query::default(), Some("hank"), Some("wrong-secret"))
            .await
            .unwrap();
        assert_eq!(meta_bad_secret.status_code, 401);

        // 5. Foreign pair body read -> 403 Forbidden (both exact and glob filters).
        let eve_reads_pair = client
            .query_with_auth(
                &Query::messages(MessageFilter {
                    from_session: Some("hank".to_owned()),
                    to_session: Some("agnes".to_owned()),
                    ..MessageFilter::default()
                }),
                Some("eve"),
                Some(&eve.session_secret),
            )
            .await
            .unwrap();
        assert_eq!(eve_reads_pair.status_code, 403);
        assert!(eve_reads_pair.body.is_err());

        let eve_reads_glob = client
            .query_with_auth(
                &Query::messages(MessageFilter {
                    from_session: Some("h*".to_owned()),
                    to_session: Some("a*".to_owned()),
                    ..MessageFilter::default()
                }),
                Some("eve"),
                Some(&eve.session_secret),
            )
            .await
            .unwrap();
        assert_eq!(eve_reads_glob.status_code, 403);

        // 6. Recipient agnes can read hank -> agnes message body via explicit pair filter.
        let agnes_reads_pair = client
            .query_with_auth(
                &Query::messages(MessageFilter {
                    from_session: Some("hank".to_owned()),
                    to_session: Some("agnes".to_owned()),
                    ..MessageFilter::default()
                }),
                Some("agnes"),
                Some(&agnes.session_secret),
            )
            .await
            .unwrap();
        assert_eq!(agnes_reads_pair.status_code, 200);
        let QueryResponse::Messages(agnes_rows) = agnes_reads_pair.body.unwrap().data else {
            panic!("expected Messages response");
        };
        assert_eq!(agnes_rows.len(), 1);
        assert_eq!(agnes_rows[0].body.as_deref(), Some("HANK_AGNES_PRIVATE"));

        // 7. Unscoped body query for eve with limit=1 enforces participant scoping in SQL
        //    before LIMIT: returns eve's older message and never leaks hank -> agnes.
        let eve_own = client
            .query_with_auth(
                &Query {
                    view: QueryView::Messages,
                    limit: Some(1),
                    include_body: true,
                    ..Query::default()
                },
                Some("eve"),
                Some(&eve.session_secret),
            )
            .await
            .unwrap();
        assert_eq!(eve_own.status_code, 200);
        let QueryResponse::Messages(eve_rows) = eve_own.body.unwrap().data else {
            panic!("expected Messages response");
        };
        assert_eq!(eve_rows.len(), 1);
        assert_eq!(eve_rows[0].id, eve_msg.id);
        assert_eq!(eve_rows[0].body.as_deref(), Some("EVE_TO_AGNES"));

        server.abort();
    }

    #[tokio::test]
    async fn http_register_and_query_round_trip_conversation_id_metadata_and_validation() {
        use crate::core::SessionSelector;

        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(SqliteStore::open_in_memory().unwrap()),
            config.sessions.clone(),
            config.display.clone(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(broker, &config);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = BrokerClient::from_socket_addr(addr, DEFAULT_CLIENT_TIMEOUT).unwrap();
        let raw_http = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Register with conversation_id + metadata and without them.
        let with_meta = client
            .register_session(&RegisterParams {
                session_id: Some("peer-meta".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo/a".to_owned(),
                conversation_id: Some("conv-http-01".to_owned()),
                metadata: BTreeMap::from([("pane".to_owned(), "p1".to_owned())]),
                ..RegisterParams::default()
            })
            .await
            .unwrap();
        assert_eq!(with_meta.status_code, 200);
        let with_meta_body = with_meta.body.unwrap();
        assert_eq!(
            with_meta_body.session.conversation_id.as_deref(),
            Some("conv-http-01")
        );
        assert_eq!(
            with_meta_body.session.metadata,
            BTreeMap::from([("pane".to_owned(), "p1".to_owned())])
        );

        let without_meta = client
            .register_session(&RegisterParams {
                session_id: Some("peer-plain".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/b".to_owned(),
                ..RegisterParams::default()
            })
            .await
            .unwrap();
        assert_eq!(without_meta.status_code, 200);
        let without_meta_body = without_meta.body.unwrap();
        assert_eq!(without_meta_body.session.conversation_id, None);
        assert!(without_meta_body.session.metadata.is_empty());

        // 2. Reconnect preserves omitted conversation_id and merges metadata.
        let merged = client
            .register_session(&RegisterParams {
                session_id: Some("peer-meta".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo/a".to_owned(),
                session_secret: Some(with_meta_body.session_secret.clone()),
                metadata: BTreeMap::from([("role".to_owned(), "worker".to_owned())]),
                ..RegisterParams::default()
            })
            .await
            .unwrap();
        assert_eq!(merged.status_code, 200);
        let merged_body = merged.body.unwrap();
        assert!(!merged_body.created);
        assert_eq!(
            merged_body.session.conversation_id.as_deref(),
            Some("conv-http-01")
        );
        assert_eq!(
            merged_body.session.metadata,
            BTreeMap::from([
                ("pane".to_owned(), "p1".to_owned()),
                ("role".to_owned(), "worker".to_owned()),
            ])
        );

        // 3. Invalid conversation_id and invalid metadata return HTTP 400 Bad Request.
        let bad_conv = client
            .register_session(&RegisterParams {
                session_id: Some("bad-conv".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                conversation_id: Some("bad\0id".to_owned()),
                ..RegisterParams::default()
            })
            .await
            .unwrap();
        assert_eq!(bad_conv.status_code, 400);

        let bad_meta = client
            .register_session(&RegisterParams {
                session_id: Some("bad-meta".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                metadata: BTreeMap::from([("k".to_owned(), "v".repeat(513))]),
                ..RegisterParams::default()
            })
            .await
            .unwrap();
        assert_eq!(bad_meta.status_code, 400);

        // 4. POST /query filters by conversation_id and omits unset/empty keys on raw wire JSON.
        let filtered = client
            .query(&Query::sessions(SessionSelector {
                conversation_id: Some("conv-http-*".to_owned()),
                ..SessionSelector::default()
            }))
            .await
            .unwrap();
        assert_eq!(filtered.status_code, 200);
        let QueryResponse::Sessions(rows) = filtered.body.unwrap().data else {
            panic!("expected sessions view");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id.as_str(), "peer-meta");
        assert_eq!(rows[0].conversation_id.as_deref(), Some("conv-http-01"));
        assert_eq!(
            rows[0].metadata.get("role").map(String::as_str),
            Some("worker")
        );

        let raw_all: serde_json::Value = raw_http
            .post(format!("http://{addr}/query"))
            .json(&Query::default())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let plain_json = raw_all["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["session_id"] == "peer-plain")
            .unwrap();
        assert!(plain_json.get("conversation_id").is_none());
        assert!(plain_json.get("metadata").is_none());

        server.abort();
    }
}
