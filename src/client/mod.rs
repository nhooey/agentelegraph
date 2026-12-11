//! Typed localhost HTTP clients for broker management endpoints (`/healthz`, `/sessions`, `/waiters/cancel`)
//! and Streamable HTTP MCP endpoints (`/mcp`).

pub mod mcp;

use std::net::SocketAddr;
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::Instant;

use crate::core::SessionId;
use crate::protocol::http::{
    ApiErrorResponse, CancelTarget, CancelWaitersRequest, CancelWaitersResponse, HealthResponse,
    SessionsResponse,
};

/// Default request timeout for interactive broker management commands (`status`, `sessions`, `cancel-waiter`).
pub const DEFAULT_CLIENT_TIMEOUT: Duration = Duration::from_secs(3);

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
        let client = reqwest::Client::builder()
            .timeout(timeout)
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

    /// Fetches `GET /sessions`.
    pub async fn sessions(&self) -> Result<BrokerResponse<SessionsResponse>, BrokerClientError> {
        let url = format!("{}/sessions", self.base_url);
        let resp = self
            .client
            .get(&url)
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

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/healthz",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                (
                    StatusCode::OK,
                    axum::Json(serde_json::json!({ "status": "ok" })),
                )
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let started = std::time::Instant::now();
        let err = BrokerClient::probe_socket_healthz(addr, Duration::from_millis(120))
            .await
            .unwrap_err();
        let elapsed = started.elapsed();

        assert_eq!(
            err,
            BrokerClientError::TimedOut {
                url: format!("http://{addr}/healthz"),
                timeout_ms: 120,
            }
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "expected fast timeout, took {elapsed:?}"
        );

        server.abort();
    }
}
