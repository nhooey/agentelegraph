//! Typed peer-to-peer HTTP client for authenticated federation ingest (`/federation/ingest`)
//! and relay pull/ack (`/federation/pull`, `/federation/pull/ack`) endpoints.

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::redirect::Policy as RedirectPolicy;
use serde::de::DeserializeOwned;
use url::Url;

use crate::broker::ResolvedFederationPeer;
use crate::core::{DeliveryState, MessageId, NodeId, TimestampMs};
use crate::protocol::http::{
    ApiErrorResponse, FederationEnvelope, HEADER_FEDERATION_NODE_ID, IngestRequest, IngestResponse,
    PullAckRequest, PullAckResponse, PullRequest, PullResponse,
};

/// Upper bound on TCP connection establishment for outbound federation peer HTTP calls,
/// further clamped by the configured per-request timeout.
pub const DEFAULT_FEDERATION_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum HTTP response body size accepted from control endpoints (`POST /federation/ingest`
/// and `POST /federation/pull/ack`) so a misbehaving peer or proxy cannot exhaust memory.
pub const MAX_FEDERATION_CONTROL_RESPONSE_BYTES: usize = 64 * 1024;

/// Maximum HTTP response body size accepted from `POST /federation/pull` batch responses
/// (accommodating up to 64 envelopes at 512 KiB each while preventing unbounded buffering).
pub const MAX_FEDERATION_PULL_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Maximum UTF-8 byte length retained from remote error payloads recorded in `last_error`.
const MAX_ERROR_REASON_BYTES: usize = 512;

/// Upper bound on upfront `Vec::with_capacity` pre-allocation when reading a bounded response
/// body so an inflated `Content-Length` cannot trigger a large allocation before bytes arrive.
const MAX_PREALLOC_RESPONSE_BYTES: usize = 64 * 1024;

/// Exhaustive typed delivery classification returned by [`FederationClient::ingest`].
///
/// Never includes raw bearer secrets in `Display`, `Debug`, or error reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestDeliveryOutcome {
    /// Destination node confirmed local inbox ingestion (or relay cancelled a buffered message
    /// on `revoke`, returning `200 OK` with `relayed == false`).
    Accepted {
        deduplicated: bool,
        remote_message_id: Option<MessageId>,
        revoked: Option<bool>,
        state: Option<DeliveryState>,
        delivered_at: Option<TimestampMs>,
    },
    /// Relay node confirmed durable custody (`202 Accepted` or `relayed == true`).
    Relayed { deduplicated: bool },
    /// Transient transport, timeout, rate-limit, auth-rotation, or `5xx` error that should
    /// retry under exponential backoff (or fall back to a relay when direct fails).
    Retryable { status: Option<u16>, reason: String },
    /// Non-retryable `4xx` rejection (such as `400`, `403`, `404`, `422`) that should stop
    /// retrying immediately (`dead_letter`).
    Permanent { status: u16, reason: String },
}

/// Typed errors returned by [`FederationClient`] construction, `pull`, and `ack_pull`.
///
/// Error formatting never includes peer bearer secrets or embedded URL credentials.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FederationClientError {
    #[error("failed to build federation HTTP client: {message}")]
    ClientBuild { message: String },
    #[error(
        "federation request to peer \"{peer_node}\" ({endpoint}) timed out after {timeout_ms}ms"
    )]
    TimedOut {
        peer_node: NodeId,
        endpoint: String,
        timeout_ms: u64,
    },
    #[error("federation peer \"{peer_node}\" unreachable at {endpoint}: {message}")]
    Unreachable {
        peer_node: NodeId,
        endpoint: String,
        message: String,
    },
    #[error("federation peer \"{peer_node}\" rejected {endpoint} with HTTP {status}: {reason}")]
    HttpStatus {
        peer_node: NodeId,
        endpoint: String,
        status: u16,
        reason: String,
    },
    #[error(
        "federation peer \"{peer_node}\" response at {endpoint} (HTTP {status}) exceeded {max_bytes} byte limit"
    )]
    ResponseTooLarge {
        peer_node: NodeId,
        endpoint: String,
        status: u16,
        max_bytes: usize,
    },
    #[error(
        "federation peer \"{peer_node}\" returned invalid JSON at {endpoint} (HTTP {status}): {message}"
    )]
    InvalidJson {
        peer_node: NodeId,
        endpoint: String,
        status: u16,
        message: String,
    },
}

/// Typed HTTP client for node-to-node federation endpoints over `reqwest::Client`.
///
/// Always disables HTTP proxies (`.no_proxy()`), disables automatic redirects so peer bearer
/// credentials are never forwarded elsewhere, and bounds both TCP connect and total request
/// timeouts.
#[derive(Debug, Clone)]
pub struct FederationClient {
    client: reqwest::Client,
    request_timeout: Duration,
}

impl FederationClient {
    /// Builds a [`FederationClient`] with `.no_proxy()`, a bounded connect timeout
    /// (`min(request_timeout, DEFAULT_FEDERATION_CONNECT_TIMEOUT)`), and `request_timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`FederationClientError::ClientBuild`] if `reqwest::Client` initialization fails.
    pub fn new(request_timeout: Duration) -> Result<Self, FederationClientError> {
        let connect_timeout = request_timeout.min(DEFAULT_FEDERATION_CONNECT_TIMEOUT);
        Self::with_timeouts(connect_timeout, request_timeout)
    }

    /// Builds a [`FederationClient`] with explicit connect and total request timeouts,
    /// `.no_proxy()`, and redirects disabled.
    ///
    /// # Errors
    ///
    /// Returns [`FederationClientError::ClientBuild`] if `reqwest::Client` initialization fails.
    pub fn with_timeouts(
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self, FederationClientError> {
        let effective_request = request_timeout.max(Duration::from_millis(1));
        let effective_connect = connect_timeout
            .min(effective_request)
            .max(Duration::from_millis(1));
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(RedirectPolicy::none())
            .connect_timeout(effective_connect)
            .timeout(effective_request)
            .build()
            .map_err(|err| FederationClientError::ClientBuild {
                message: err.to_string(),
            })?;
        Ok(Self {
            client,
            request_timeout: effective_request,
        })
    }

    /// Posts `envelope` to `peer`'s `POST /federation/ingest` authenticated with
    /// `X-Agentelegraph-Node-Id` and `Authorization: Bearer <peer.secret>`, classifying
    /// every transport and HTTP outcome into [`IngestDeliveryOutcome`].
    pub async fn ingest(
        &self,
        local_node: &NodeId,
        peer: &ResolvedFederationPeer,
        envelope: &FederationEnvelope,
    ) -> IngestDeliveryOutcome {
        let endpoint = build_endpoint_url(&peer.url, &["federation", "ingest"]);
        let payload = IngestRequest {
            envelope: envelope.clone(),
        };
        let response = match self
            .client
            .post(endpoint)
            .header(HEADER_FEDERATION_NODE_ID, local_node.as_str())
            .bearer_auth(peer.secret.as_str())
            .timeout(self.request_timeout)
            .json(&payload)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                return IngestDeliveryOutcome::Retryable {
                    status: None,
                    reason: format_transport_error(self.request_timeout, &err),
                };
            }
        };

        let status = response.status();
        let body = match read_bounded_body(response, MAX_FEDERATION_CONTROL_RESPONSE_BYTES).await {
            Ok(bytes) => bytes,
            Err(BoundedBodyError::TooLarge { max_bytes }) => {
                return IngestDeliveryOutcome::Retryable {
                    status: Some(status.as_u16()),
                    reason: format!("federation ingest response exceeded {max_bytes} byte limit"),
                };
            }
            Err(BoundedBodyError::Read(err)) => {
                return IngestDeliveryOutcome::Retryable {
                    status: Some(status.as_u16()),
                    reason: format_body_read_error(self.request_timeout, &err),
                };
            }
        };

        classify_ingest_response(status, &body)
    }

    /// Drains a bounded batch of buffered envelopes from `relay`'s `POST /federation/pull`.
    ///
    /// # Errors
    ///
    /// Returns a [`FederationClientError`] on timeout, connectivity failure, oversized response,
    /// non-200 HTTP response, or malformed JSON.
    pub async fn pull(
        &self,
        local_node: &NodeId,
        relay: &ResolvedFederationPeer,
        request: &PullRequest,
    ) -> Result<PullResponse, FederationClientError> {
        self.post_relay_json(
            local_node,
            relay,
            &["federation", "pull"],
            request,
            MAX_FEDERATION_PULL_RESPONSE_BYTES,
        )
        .await
    }

    /// Explicitly acknowledges previously pulled envelopes on `relay`'s `POST /federation/pull/ack`.
    ///
    /// # Errors
    ///
    /// Returns a [`FederationClientError`] on timeout, connectivity failure, oversized response,
    /// non-200 HTTP response, or malformed JSON.
    pub async fn ack_pull(
        &self,
        local_node: &NodeId,
        relay: &ResolvedFederationPeer,
        request: &PullAckRequest,
    ) -> Result<PullAckResponse, FederationClientError> {
        self.post_relay_json(
            local_node,
            relay,
            &["federation", "pull", "ack"],
            request,
            MAX_FEDERATION_CONTROL_RESPONSE_BYTES,
        )
        .await
    }

    async fn post_relay_json<Req, Resp>(
        &self,
        local_node: &NodeId,
        relay: &ResolvedFederationPeer,
        segments: &[&str],
        payload: &Req,
        max_response_bytes: usize,
    ) -> Result<Resp, FederationClientError>
    where
        Req: serde::Serialize + Sync,
        Resp: DeserializeOwned,
    {
        let endpoint = build_endpoint_url(&relay.url, segments);
        let endpoint_str = endpoint.as_str().to_owned();
        let response = self
            .client
            .post(endpoint)
            .header(HEADER_FEDERATION_NODE_ID, local_node.as_str())
            .bearer_auth(relay.secret.as_str())
            .timeout(self.request_timeout)
            .json(payload)
            .send()
            .await
            .map_err(|err| {
                map_client_transport_error(
                    &relay.node_id,
                    endpoint_str.clone(),
                    self.request_timeout,
                    &err,
                )
            })?;

        let status = response.status();
        let body = read_bounded_body(response, max_response_bytes)
            .await
            .map_err(|err| match err {
                BoundedBodyError::TooLarge { max_bytes } => {
                    FederationClientError::ResponseTooLarge {
                        peer_node: relay.node_id.clone(),
                        endpoint: endpoint_str.clone(),
                        status: status.as_u16(),
                        max_bytes,
                    }
                }
                BoundedBodyError::Read(read_err) => map_client_transport_error(
                    &relay.node_id,
                    endpoint_str.clone(),
                    self.request_timeout,
                    &read_err,
                ),
            })?;

        if !status.is_success() {
            return Err(FederationClientError::HttpStatus {
                peer_node: relay.node_id.clone(),
                endpoint: endpoint_str,
                status: status.as_u16(),
                reason: extract_error_reason(status, &body),
            });
        }

        serde_json::from_slice::<Resp>(&body).map_err(|err| FederationClientError::InvalidJson {
            peer_node: relay.node_id.clone(),
            endpoint: endpoint_str,
            status: status.as_u16(),
            message: truncate_utf8(&err.to_string(), MAX_ERROR_REASON_BYTES),
        })
    }
}

enum BoundedBodyError {
    TooLarge { max_bytes: usize },
    Read(reqwest::Error),
}

async fn read_bounded_body(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, BoundedBodyError> {
    if let Some(content_length) = response.content_length()
        && u64::try_from(max_bytes).is_ok_and(|limit| content_length > limit)
    {
        return Err(BoundedBodyError::TooLarge { max_bytes });
    }
    let initial_capacity = response
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(max_bytes).min(MAX_PREALLOC_RESPONSE_BYTES));
    let mut buf = Vec::with_capacity(initial_capacity);
    while let Some(chunk) = response.chunk().await.map_err(BoundedBodyError::Read)? {
        if chunk.len() > max_bytes.saturating_sub(buf.len()) {
            return Err(BoundedBodyError::TooLarge { max_bytes });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Joins federation endpoint path segments cleanly onto a validated peer base [`Url`],
/// preserving any configured base path prefix with or without a trailing slash.
pub(crate) fn build_endpoint_url(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    if let Ok(mut path_segments) = url.path_segments_mut() {
        path_segments.pop_if_empty();
        path_segments.extend(segments);
    }
    url
}

/// Pure HTTP status and body classifier for `POST /federation/ingest`.
///
/// Reversible status-code policy decisions:
/// - `401 Unauthorized` is classified as [`IngestDeliveryOutcome::Retryable`] so transient
///   secret-rotation mismatches preserve queued envelopes under exponential backoff rather than
///   permanently dead-lettering messages.
/// - `501 Not Implemented` is classified as [`IngestDeliveryOutcome::Retryable`] alongside other
///   `5xx` responses so rolling upgrades where a peer does not yet support a newer envelope kind
///   recover automatically once upgraded.
/// - `400`, `403`, `404`, `422`, and other client `4xx` errors (excluding `401`, `408`, `429`)
///   are classified as [`IngestDeliveryOutcome::Permanent`] so malformed payloads, policy denials,
///   anti-spoofing rejections, and unknown targets dead-letter immediately without retry loops.
#[must_use]
pub(crate) fn classify_ingest_response(status: StatusCode, body: &[u8]) -> IngestDeliveryOutcome {
    let code = status.as_u16();
    match status {
        StatusCode::OK => match serde_json::from_slice::<IngestResponse>(body) {
            Ok(resp) if !resp.accepted => IngestDeliveryOutcome::Retryable {
                status: Some(code),
                reason: "peer returned accepted=false on HTTP 200".to_owned(),
            },
            Ok(resp) if resp.relayed => IngestDeliveryOutcome::Relayed {
                deduplicated: resp.deduplicated,
            },
            Ok(resp) => IngestDeliveryOutcome::Accepted {
                deduplicated: resp.deduplicated,
                remote_message_id: resp.remote_message_id,
                revoked: resp.revoked,
                state: resp.state,
                delivered_at: resp.delivered_at,
            },
            Err(err) => IngestDeliveryOutcome::Retryable {
                status: Some(code),
                reason: truncate_utf8(
                    &format!("malformed ingest JSON response: {err}"),
                    MAX_ERROR_REASON_BYTES,
                ),
            },
        },
        StatusCode::ACCEPTED => match serde_json::from_slice::<IngestResponse>(body) {
            Ok(resp) if !resp.accepted => IngestDeliveryOutcome::Retryable {
                status: Some(code),
                reason: "relay returned accepted=false on HTTP 202".to_owned(),
            },
            Ok(resp) => IngestDeliveryOutcome::Relayed {
                deduplicated: resp.deduplicated,
            },
            Err(err) => IngestDeliveryOutcome::Retryable {
                status: Some(code),
                reason: truncate_utf8(
                    &format!("malformed relay ingest JSON response: {err}"),
                    MAX_ERROR_REASON_BYTES,
                ),
            },
        },
        _ if status.is_success() => IngestDeliveryOutcome::Retryable {
            status: Some(code),
            reason: format!("unexpected HTTP {code} success status from federation ingest"),
        },
        StatusCode::UNAUTHORIZED | StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS => {
            IngestDeliveryOutcome::Retryable {
                status: Some(code),
                reason: extract_error_reason(status, body),
            }
        }
        _ if status.is_client_error() => IngestDeliveryOutcome::Permanent {
            status: code,
            reason: extract_error_reason(status, body),
        },
        _ => IngestDeliveryOutcome::Retryable {
            status: Some(code),
            reason: extract_error_reason(status, body),
        },
    }
}

fn extract_error_reason(status: StatusCode, body: &[u8]) -> String {
    if let Ok(api_err) = serde_json::from_slice::<ApiErrorResponse>(body) {
        let trimmed = api_err.error.trim();
        if !trimmed.is_empty() {
            return truncate_utf8(trimmed, MAX_ERROR_REASON_BYTES);
        }
    }
    let fallback = status.canonical_reason().unwrap_or("HTTP error");
    format!("HTTP {} {fallback}", status.as_u16())
}

fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &raw[..end])
}

fn format_transport_error(timeout: Duration, err: &reqwest::Error) -> String {
    if err.is_timeout() {
        format!(
            "federation request timed out after {}ms",
            duration_to_ms(timeout)
        )
    } else {
        truncate_utf8(&err.to_string(), MAX_ERROR_REASON_BYTES)
    }
}

fn format_body_read_error(timeout: Duration, err: &reqwest::Error) -> String {
    if err.is_timeout() {
        format!(
            "federation response body timed out after {}ms",
            duration_to_ms(timeout)
        )
    } else {
        truncate_utf8(
            &format!("truncated or unreadable federation response body: {err}"),
            MAX_ERROR_REASON_BYTES,
        )
    }
}

fn map_client_transport_error(
    peer_node: &NodeId,
    endpoint: String,
    timeout: Duration,
    err: &reqwest::Error,
) -> FederationClientError {
    if err.is_timeout() {
        FederationClientError::TimedOut {
            peer_node: peer_node.clone(),
            endpoint,
            timeout_ms: duration_to_ms(timeout),
        }
    } else {
        FederationClientError::Unreachable {
            peer_node: peer_node.clone(),
            endpoint,
            message: truncate_utf8(&err.to_string(), MAX_ERROR_REASON_BYTES),
        }
    }
}

fn duration_to_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::net::TcpListener;

    use crate::core::{EnvelopeId, MessageId, SessionSecret, TimestampMs};
    use crate::protocol::http::FederationMessagePayload;

    use super::*;

    fn test_peer(url: &str, secret: &str) -> ResolvedFederationPeer {
        ResolvedFederationPeer {
            node_id: NodeId::parse("laptop-2").unwrap(),
            url: Url::parse(url).unwrap(),
            secret: SessionSecret::parse(secret).unwrap(),
            secret_env: None,
            via: None,
            trusted_relay: false,
            relay_for_nodes: BTreeSet::new(),
        }
    }

    fn sample_envelope() -> FederationEnvelope {
        let ts = TimestampMs::new(1_700_000_000_000).unwrap();
        FederationEnvelope::for_message(
            EnvelopeId::from_timestamp_and_counter(ts, 1).unwrap(),
            NodeId::parse("laptop-1").unwrap(),
            NodeId::parse("laptop-2").unwrap(),
            Some(MessageId::new(10).unwrap()),
            &FederationMessagePayload {
                from_session: "hank".to_owned(),
                to_session: "agnes".to_owned(),
                thread_id: None,
                body: "hello".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: false,
                ack_timeout_seconds: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn build_endpoint_url_handles_root_and_prefixed_paths() {
        let root = Url::parse("http://127.0.0.1:7337").unwrap();
        assert_eq!(
            build_endpoint_url(&root, &["federation", "ingest"]).as_str(),
            "http://127.0.0.1:7337/federation/ingest"
        );

        let root_slash = Url::parse("http://127.0.0.1:7337/").unwrap();
        assert_eq!(
            build_endpoint_url(&root_slash, &["federation", "pull", "ack"]).as_str(),
            "http://127.0.0.1:7337/federation/pull/ack"
        );

        let prefixed = Url::parse("https://relay.example.internal:7337/broker").unwrap();
        assert_eq!(
            build_endpoint_url(&prefixed, &["federation", "pull"]).as_str(),
            "https://relay.example.internal:7337/broker/federation/pull"
        );

        let prefixed_slash = Url::parse("https://relay.example.internal:7337/broker/").unwrap();
        assert_eq!(
            build_endpoint_url(&prefixed_slash, &["federation", "ingest"]).as_str(),
            "https://relay.example.internal:7337/broker/federation/ingest"
        );
    }

    #[test]
    fn classify_ingest_response_maps_200_202_permanent_4xx_and_retryable_statuses() {
        let msg_id = MessageId::new(42).unwrap();
        let accepted_body =
            serde_json::to_vec(&IngestResponse::accepted_local(msg_id, false)).unwrap();
        assert_eq!(
            classify_ingest_response(StatusCode::OK, &accepted_body),
            IngestDeliveryOutcome::Accepted {
                deduplicated: false,
                remote_message_id: Some(msg_id),
                revoked: None,
                state: None,
                delivered_at: None,
            }
        );

        let relayed_200_body = serde_json::to_vec(&IngestResponse::relayed(true)).unwrap();
        assert_eq!(
            classify_ingest_response(StatusCode::OK, &relayed_200_body),
            IngestDeliveryOutcome::Relayed { deduplicated: true }
        );

        let relayed_202_body = serde_json::to_vec(&IngestResponse::relayed(false)).unwrap();
        assert_eq!(
            classify_ingest_response(StatusCode::ACCEPTED, &relayed_202_body),
            IngestDeliveryOutcome::Relayed {
                deduplicated: false,
            }
        );

        // Malformed 200 body -> Retryable.
        assert!(matches!(
            classify_ingest_response(StatusCode::OK, b"{truncated"),
            IngestDeliveryOutcome::Retryable {
                status: Some(200),
                ..
            }
        ));

        // accepted=false on 200/202 -> Retryable.
        let unaccepted = serde_json::to_vec(&IngestResponse {
            accepted: false,
            relayed: false,
            deduplicated: false,
            remote_message_id: None,
            revoked: None,
            state: None,
            delivered_at: None,
        })
        .unwrap();
        assert!(matches!(
            classify_ingest_response(StatusCode::OK, &unaccepted),
            IngestDeliveryOutcome::Retryable {
                status: Some(200),
                ..
            }
        ));

        // Permanent 4xx rejections (400, 403, 404, 422).
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::UNPROCESSABLE_ENTITY,
        ] {
            let err_body = serde_json::to_vec(&ApiErrorResponse::new("policy denied")).unwrap();
            assert_eq!(
                classify_ingest_response(status, &err_body),
                IngestDeliveryOutcome::Permanent {
                    status: status.as_u16(),
                    reason: "policy denied".to_owned(),
                }
            );
        }

        // Retryable statuses (401, 408, 429, 500, 501, 502, 503, 504).
        for status in [
            StatusCode::UNAUTHORIZED,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::NOT_IMPLEMENTED,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            let err_body = serde_json::to_vec(&ApiErrorResponse::new("try later")).unwrap();
            assert_eq!(
                classify_ingest_response(status, &err_body),
                IngestDeliveryOutcome::Retryable {
                    status: Some(status.as_u16()),
                    reason: "try later".to_owned(),
                },
                "expected Retryable for HTTP {}",
                status.as_u16()
            );
        }
    }

    #[tokio::test]
    async fn federation_client_sends_auth_headers_and_never_leaks_secret_on_error() {
        let secret_value = "super-sensitive-peer-token-xyz";

        // 1. Unreachable closed port -> Retryable without leaking secret.
        let unused_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = unused_listener.local_addr().unwrap();
        drop(unused_listener);

        let client = FederationClient::new(Duration::from_millis(500)).unwrap();
        let local_node = NodeId::parse("laptop-1").unwrap();
        let unreachable_peer = test_peer(&format!("http://{closed_addr}"), secret_value);
        let outcome = client
            .ingest(&local_node, &unreachable_peer, &sample_envelope())
            .await;
        assert!(matches!(
            outcome,
            IngestDeliveryOutcome::Retryable { status: None, .. }
        ));
        assert!(!format!("{outcome:?}").contains(secret_value));

        let pull_err = client
            .pull(&local_node, &unreachable_peer, &PullRequest::default())
            .await
            .unwrap_err();
        assert!(!pull_err.to_string().contains(secret_value));
        assert!(!format!("{pull_err:?}").contains(secret_value));

        // 2. Live mock server verifying X-Agentelegraph-Node-Id and Authorization headers across
        //    ingest, pull, and pull/ack.
        let app = Router::new()
            .route(
                "/federation/ingest",
                post(|headers: axum::http::HeaderMap| async move {
                    let node_hdr = headers
                        .get(HEADER_FEDERATION_NODE_ID)
                        .and_then(|v| v.to_str().ok());
                    let auth_hdr = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok());
                    if node_hdr == Some("laptop-1")
                        && auth_hdr == Some("Bearer super-sensitive-peer-token-xyz")
                    {
                        (
                            StatusCode::OK,
                            Json(IngestResponse::accepted_local(
                                MessageId::new(7).unwrap(),
                                false,
                            )),
                        )
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(IngestResponse::relayed(false)),
                        )
                    }
                }),
            )
            .route(
                "/federation/pull",
                post(|headers: axum::http::HeaderMap| async move {
                    let ok = headers
                        .get(HEADER_FEDERATION_NODE_ID)
                        .and_then(|v| v.to_str().ok())
                        == Some("laptop-1")
                        && headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            == Some("Bearer super-sensitive-peer-token-xyz");
                    if ok {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "envelopes": [],
                                "has_more": false
                            })),
                        )
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({
                                "error": "unauthorized federation peer"
                            })),
                        )
                    }
                }),
            )
            .route(
                "/federation/pull/ack",
                post(|headers: axum::http::HeaderMap| async move {
                    let ok = headers
                        .get(HEADER_FEDERATION_NODE_ID)
                        .and_then(|v| v.to_str().ok())
                        == Some("laptop-1")
                        && headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            == Some("Bearer super-sensitive-peer-token-xyz");
                    if ok {
                        (StatusCode::OK, Json(PullAckResponse { acked_count: 2 }))
                    } else {
                        (
                            StatusCode::FORBIDDEN,
                            Json(PullAckResponse { acked_count: 0 }),
                        )
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let live_peer = test_peer(&format!("http://{addr}"), secret_value);
        let accepted = client
            .ingest(&local_node, &live_peer, &sample_envelope())
            .await;
        assert_eq!(
            accepted,
            IngestDeliveryOutcome::Accepted {
                deduplicated: false,
                remote_message_id: Some(MessageId::new(7).unwrap()),
                revoked: None,
                state: None,
                delivered_at: None,
            }
        );

        let pulled = client
            .pull(&local_node, &live_peer, &PullRequest::default())
            .await
            .unwrap();
        assert!(pulled.envelopes.is_empty());
        assert!(!pulled.has_more);

        let acked = client
            .ack_pull(&local_node, &live_peer, &PullAckRequest::default())
            .await
            .unwrap();
        assert_eq!(acked, PullAckResponse { acked_count: 2 });

        let wrong_secret_peer = test_peer(&format!("http://{addr}"), "wrong-secret-do-not-leak");
        let pull_unauth = client
            .pull(&local_node, &wrong_secret_peer, &PullRequest::default())
            .await
            .unwrap_err();
        assert!(matches!(
            pull_unauth,
            FederationClientError::HttpStatus { status: 401, .. }
        ));
        assert!(!pull_unauth.to_string().contains("wrong-secret-do-not-leak"));

        server.abort();
    }

    #[tokio::test]
    async fn federation_client_rejects_oversized_responses_without_buffering_past_cap() {
        use axum::body::{Body, Bytes};
        use axum::response::Response;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        static CHUNK_4K: [u8; 4 * 1024] = [b'x'; 4 * 1024];

        let app = Router::new()
            // Infinite chunked stream (no Content-Length): an unbounded reader would hang or OOM.
            .route(
                "/federation/ingest",
                post(|| async move {
                    let stream = futures_util::stream::repeat_with(|| {
                        Ok::<Bytes, std::io::Error>(Bytes::from_static(&CHUNK_4K))
                    });
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from_stream(stream))
                        .unwrap()
                }),
            )
            // Control ack_pull returning MAX_FEDERATION_CONTROL_RESPONSE_BYTES + 1 bytes.
            .route(
                "/federation/pull/ack",
                post(|| async move {
                    let oversized = vec![b'a'; MAX_FEDERATION_CONTROL_RESPONSE_BYTES + 1];
                    (StatusCode::OK, oversized)
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = FederationClient::new(Duration::from_secs(2)).unwrap();
        let local_node = NodeId::parse("laptop-1").unwrap();
        let peer = test_peer(&format!("http://{addr}"), "peer-secret-no-leak");

        // 1. Infinite chunked ingest stream -> aborted promptly with Retryable (not timeout/OOM).
        let ingest_outcome = tokio::time::timeout(
            Duration::from_secs(1),
            client.ingest(&local_node, &peer, &sample_envelope()),
        )
        .await
        .expect("bounded reader must abort infinite stream immediately");
        assert!(
            matches!(
                ingest_outcome,
                IngestDeliveryOutcome::Retryable {
                    status: Some(200),
                    ref reason,
                } if reason.contains("exceeded")
            ),
            "unexpected ingest outcome: {ingest_outcome:?}"
        );

        // 2. Oversized ack_pull response -> typed FederationClientError::ResponseTooLarge.
        let ack_err = client
            .ack_pull(&local_node, &peer, &PullAckRequest::default())
            .await
            .unwrap_err();
        assert_eq!(
            ack_err,
            FederationClientError::ResponseTooLarge {
                peer_node: peer.node_id.clone(),
                endpoint: format!("http://{addr}/federation/pull/ack"),
                status: 200,
                max_bytes: MAX_FEDERATION_CONTROL_RESPONSE_BYTES,
            }
        );

        // 3. Raw HTTP responder advertising Content-Length > 32 MiB and sending zero body bytes:
        //    upfront Content-Length check MUST reject immediately with ResponseTooLarge instead
        //    of waiting for body bytes or timing out.
        let raw_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let raw_addr = raw_listener.local_addr().unwrap();
        let raw_server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = raw_listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf).await;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    MAX_FEDERATION_PULL_RESPONSE_BYTES + 1
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.flush().await;
                std::future::pending::<()>().await;
            }
        });
        let raw_peer = test_peer(&format!("http://{raw_addr}"), "peer-secret-no-leak");
        let pull_err = tokio::time::timeout(
            Duration::from_secs(1),
            client.pull(&local_node, &raw_peer, &PullRequest::default()),
        )
        .await
        .expect("Content-Length pre-check must reject immediately without waiting for body")
        .unwrap_err();
        assert_eq!(
            pull_err,
            FederationClientError::ResponseTooLarge {
                peer_node: raw_peer.node_id.clone(),
                endpoint: format!("http://{raw_addr}/federation/pull"),
                status: 200,
                max_bytes: MAX_FEDERATION_PULL_RESPONSE_BYTES,
            }
        );

        raw_server.abort();
        server.abort();
    }
}
