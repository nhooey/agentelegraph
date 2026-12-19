//! Typed localhost HTTP clients for broker management endpoints
//! (`/healthz`, `/activity`, `/sessions`, `/sessions/register`, `/messages`, `/messages/{id}`,
//! `/messages/{id}/status`, `/messages/send`, `/messages/wait`, `/messages/revoke`,
//! `/waiters/cancel`)
//! and Streamable HTTP MCP endpoints (`/mcp`).

pub mod mcp;

use std::net::SocketAddr;
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::Instant;

use crate::core::SessionId;
use crate::protocol::http::{
    AckMessageParams, AckMessageResponse, ActivityQueryParams, ActivityResponse, ApiErrorResponse,
    CancelTarget, CancelWaitersRequest, CancelWaitersResponse, HEADER_SESSION_ID,
    HEADER_SESSION_SECRET, HealthResponse, ListMessagesQueryParams, MessageHistoryResponse,
    MessageStatusResponse, RegisterParams, RegisterResponse, RevokeMessageParams,
    RevokeMessageResponse, SendMessageParams, SendMessageResponse, SessionsResponse,
    UpdateMessageStatusRequest, WaitForMessageParams, WaitForMessageResponse,
};

/// Default request timeout for interactive broker management commands (`status`, `sessions`, `cancel-waiter`).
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

    /// Fetches `GET /activity` with optional `window_seconds`, `waiting_only`, and `limit` filters.
    pub async fn activity(
        &self,
        params: &ActivityQueryParams,
    ) -> Result<BrokerResponse<ActivityResponse>, BrokerClientError> {
        let url = format!("{}/activity", self.base_url);
        let mut query_pairs: Vec<(&str, String)> = Vec::new();
        if let Some(window_seconds) = params.window_seconds {
            query_pairs.push(("window_seconds", window_seconds.to_string()));
        }
        if let Some(waiting_only) = params.waiting_only {
            query_pairs.push(("waiting_only", waiting_only.to_string()));
        }
        if let Some(limit) = params.limit {
            query_pairs.push(("limit", limit.to_string()));
        }
        let resp = self
            .client
            .get(&url)
            .timeout(self.timeout)
            .query(&query_pairs)
            .send()
            .await
            .map_err(|err| map_send_error(&url, self.timeout, &err))?;
        decode_broker_response(url, self.timeout, resp).await
    }

    /// Fetches `GET /sessions`.
    pub async fn sessions(&self) -> Result<BrokerResponse<SessionsResponse>, BrokerClientError> {
        let url = format!("{}/sessions", self.base_url);
        let resp = self
            .client
            .get(&url)
            .timeout(self.timeout)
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

    /// Fetches `GET /messages` authenticated via `X-Agentelegraph-Session-Id` and
    /// `X-Agentelegraph-Session-Secret` HTTP headers.
    pub async fn list_messages(
        &self,
        session_id: Option<&str>,
        session_secret: Option<&str>,
        params: &ListMessagesQueryParams,
    ) -> Result<BrokerResponse<MessageHistoryResponse>, BrokerClientError> {
        let url = format!("{}/messages", self.base_url);
        let mut query_pairs: Vec<(&str, String)> = Vec::new();
        if let Some(ref peer) = params.peer {
            query_pairs.push(("peer", peer.clone()));
        }
        if let Some(ref thread_id) = params.thread_id {
            query_pairs.push(("thread_id", thread_id.clone()));
        }
        if let Some(since_id) = params.since_id {
            query_pairs.push(("since_id", since_id.to_string()));
        }
        if let Some(limit) = params.limit {
            query_pairs.push(("limit", limit.to_string()));
        }
        let mut req = self
            .client
            .get(&url)
            .timeout(self.timeout)
            .query(&query_pairs);
        if let Some(id) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header(HEADER_SESSION_ID, id);
        }
        if let Some(secret) = session_secret.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header(HEADER_SESSION_SECRET, secret);
        }
        let resp = req
            .send()
            .await
            .map_err(|err| map_send_error(&url, self.timeout, &err))?;
        decode_broker_response(url, self.timeout, resp).await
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
        let mut req = self.client.get(&url).timeout(self.timeout);
        if let Some(id) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header(HEADER_SESSION_ID, id);
        }
        if let Some(secret) = session_secret.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header(HEADER_SESSION_SECRET, secret);
        }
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

    use super::*;

    #[tokio::test]
    async fn broker_client_round_trips_healthz_sessions_and_cancel_waiters() {
        let config = load_config(None, &BTreeMap::new(), &FlagOverrides::default())
            .unwrap()
            .config;
        let broker = BrokerService::new(
            Box::new(InMemoryStore::new()),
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

        let sessions_resp = client.sessions().await.unwrap();
        assert!(sessions_resp.is_success());
        let sessions = sessions_resp.body.unwrap().sessions;
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id.as_str(), "agy-client");
        assert_eq!(sessions[0].vendor, "antigravity");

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
    async fn list_messages_http_enforces_header_auth_scoping_and_filters() {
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

        // 1. Missing headers -> 401 Unauthorized.
        let no_headers = client
            .list_messages(None, None, &ListMessagesQueryParams::default())
            .await
            .unwrap();
        assert_eq!(no_headers.status_code, 401);

        let missing_secret = client
            .list_messages(Some("hank"), None, &ListMessagesQueryParams::default())
            .await
            .unwrap();
        assert_eq!(missing_secret.status_code, 401);

        // 2. Wrong secret -> 403 Forbidden.
        let wrong_secret = client
            .list_messages(
                Some("hank"),
                Some("wrong-secret"),
                &ListMessagesQueryParams::default(),
            )
            .await
            .unwrap();
        assert_eq!(wrong_secret.status_code, 403);

        // 3. Query-string secret without headers -> 401; with headers -> 400.
        let raw_http = reqwest::Client::builder().no_proxy().build().unwrap();
        let qs_no_hdr = raw_http
            .get(format!(
                "http://{addr}/messages?session_id=hank&session_secret={}",
                hank.session_secret
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(qs_no_hdr.status(), reqwest::StatusCode::UNAUTHORIZED);

        let qs_with_hdr = raw_http
            .get(format!(
                "http://{addr}/messages?session_secret={}",
                hank.session_secret
            ))
            .header(HEADER_SESSION_ID, "hank")
            .header(HEADER_SESSION_SECRET, &hank.session_secret)
            .send()
            .await
            .unwrap();
        assert_eq!(qs_with_hdr.status(), reqwest::StatusCode::BAD_REQUEST);

        // 4. Authorized hank query returns both messages ordered id ASC.
        let hank_hist = client
            .list_messages(
                Some("hank"),
                Some(&hank.session_secret),
                &ListMessagesQueryParams {
                    peer: Some("agnes".to_owned()),
                    thread_id: Some("Deploy".to_owned()),
                    since_id: None,
                    limit: Some(10),
                },
            )
            .await
            .unwrap();
        assert_eq!(hank_hist.status_code, 200);
        let msgs = hank_hist.body.unwrap().messages;
        assert_eq!(
            msgs.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m1.id, m2.id]
        );

        // 5. since_id pagination returns only m2.
        let since_resp = client
            .list_messages(
                Some("hank"),
                Some(&hank.session_secret),
                &ListMessagesQueryParams {
                    since_id: Some(m1.id.as_i64()),
                    ..ListMessagesQueryParams::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(since_resp.status_code, 200);
        let since_msgs = since_resp.body.unwrap().messages;
        assert_eq!(since_msgs.len(), 1);
        assert_eq!(since_msgs[0].id, m2.id);

        // 6. Third-party eve cannot see hank <-> agnes messages.
        let eve_resp = client
            .list_messages(
                Some("eve"),
                Some(&eve.session_secret),
                &ListMessagesQueryParams {
                    peer: Some("agnes".to_owned()),
                    ..ListMessagesQueryParams::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(eve_resp.status_code, 200);
        assert!(eve_resp.body.unwrap().messages.is_empty());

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
}
