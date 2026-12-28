//! Typed localhost HTTP clients for broker management endpoints
//! (`/healthz`, `/query`, `/sessions/register`, `/messages/{id}`, `/messages/{id}/status`,
//! `/messages/send`, `/messages/wait`, `/messages/revoke`, `/waiters/cancel`)
//! and Streamable HTTP MCP endpoints (`/mcp`).

pub mod federation;
pub mod mcp;
#[cfg(test)]
mod tests;

pub use federation::{
    DEFAULT_FEDERATION_CONNECT_TIMEOUT, FederationClient, FederationClientError,
    IngestDeliveryOutcome, MAX_FEDERATION_CONTROL_RESPONSE_BYTES,
    MAX_FEDERATION_PULL_RESPONSE_BYTES,
};

use std::net::SocketAddr;
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::Instant;

use crate::core::SessionId;
use crate::protocol::http::{
    AckMessageParams, AckMessageResponse, ApiErrorResponse, CancelTarget, CancelWaitersRequest,
    CancelWaitersResponse, CommandEnvelope, HEADER_ADMIN_TOKEN, HEADER_SESSION_ID,
    HEADER_SESSION_SECRET, HealthResponse, MessageStatusResponse, Query, QueryResponse,
    RegisterParams, RegisterResponse, RevokeMessageParams, RevokeMessageResponse,
    SendMessageParams, SendMessageResponse, UpdateMessageStatusRequest, WaitForMessageParams,
    WaitForMessageResponse,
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
    ) -> Result<BrokerResponse<CommandEnvelope<RegisterResponse>>, BrokerClientError> {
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
    ) -> Result<BrokerResponse<CommandEnvelope<AckMessageResponse>>, BrokerClientError> {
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
    ) -> Result<BrokerResponse<CommandEnvelope<SendMessageResponse>>, BrokerClientError> {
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
    ) -> Result<BrokerResponse<CommandEnvelope<WaitForMessageResponse>>, BrokerClientError> {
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
    ) -> Result<BrokerResponse<CommandEnvelope<RevokeMessageResponse>>, BrokerClientError> {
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
        self.cancel_waiters_with_auth(target, None, None).await
    }

    /// Sends `POST /waiters/cancel` for `target` with optional `session_secret` (for scoped
    /// session cancellation) or operator `admin_token` (for `CancelTarget::All`).
    pub async fn cancel_waiters_with_auth(
        &self,
        target: &CancelTarget,
        session_secret: Option<&str>,
        admin_token: Option<&str>,
    ) -> Result<BrokerResponse<CancelWaitersResponse>, BrokerClientError> {
        let payload = CancelWaitersRequest::from(target).with_session_secret(session_secret);
        self.send_cancel_waiters(&payload, admin_token).await
    }

    /// Sends a scoped `POST /waiters/cancel` with `clean_exit: true` for `session_id`
    /// so its parked waiter is cancelled and the session becomes immediately reclaimable.
    pub async fn cancel_waiters_on_exit(
        &self,
        session_id: &SessionId,
    ) -> Result<BrokerResponse<CancelWaitersResponse>, BrokerClientError> {
        self.cancel_waiters_on_exit_with_secret(session_id, None)
            .await
    }

    /// Sends a scoped `POST /waiters/cancel` with `clean_exit: true` and `session_secret`
    /// for `session_id`.
    pub async fn cancel_waiters_on_exit_with_secret(
        &self,
        session_id: &SessionId,
        session_secret: Option<&str>,
    ) -> Result<BrokerResponse<CancelWaitersResponse>, BrokerClientError> {
        let payload =
            CancelWaitersRequest::for_session_exit(session_id).with_session_secret(session_secret);
        self.send_cancel_waiters(&payload, None).await
    }

    async fn send_cancel_waiters(
        &self,
        payload: &CancelWaitersRequest,
        admin_token: Option<&str>,
    ) -> Result<BrokerResponse<CancelWaitersResponse>, BrokerClientError> {
        let url = format!("{}/waiters/cancel", self.base_url);
        let mut req = self.client.post(&url).timeout(self.timeout).json(payload);
        if let Some(token) = admin_token.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header(HEADER_ADMIN_TOKEN, token);
        }
        let resp = req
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
