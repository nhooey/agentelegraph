//! Fast HTTP `/healthz` probe shared by `agentelegraph status` and `agentelegraph launch`.

use std::net::SocketAddr;
use std::time::Duration;

/// Default `/healthz` preflight timeout in milliseconds for `agentelegraph launch --check-broker`.
pub const DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS: u64 = 300;

/// Default `/healthz` timeout in milliseconds for `agentelegraph status`.
pub const DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS: u64 = 3_000;

/// Process exit code returned when `--check-broker` detects an unreachable or unhealthy broker
/// (`EX_UNAVAILABLE` from `<sysexits.h>`).
pub const EXIT_BROKER_UNAVAILABLE: u8 = 69;

/// Parsed response from the broker's `/healthz` endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthzResponse {
    pub url: String,
    pub status_code: u16,
    pub body: serde_json::Value,
}

impl HealthzResponse {
    /// Returns `true` when the broker responded with HTTP 2xx and did not report a non-`ok` status.
    pub fn is_healthy(&self) -> bool {
        (200..300).contains(&self.status_code)
            && self
                .body
                .get("status")
                .and_then(serde_json::Value::as_str)
                .is_none_or(|status| status == "ok")
    }
}

/// Structured failure from probing the broker's `/healthz` endpoint.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HealthzError {
    #[error("broker /healthz probe timed out after {timeout_ms}ms at {url}")]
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
}

/// Pure helper that constructs the broker's `/healthz` URL from its bound socket address.
pub fn healthz_url(bind_addr: SocketAddr) -> String {
    format!("http://{bind_addr}/healthz")
}

/// Pure validation step converting a fetched `/healthz` response into a healthy response or a
/// structured [`HealthzError::Unhealthy`] error.
pub fn validate_healthz_response(
    response: HealthzResponse,
) -> Result<HealthzResponse, HealthzError> {
    if response.is_healthy() {
        return Ok(response);
    }

    let detail = response
        .body
        .get("error")
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            response
                .body
                .get("status")
                .and_then(serde_json::Value::as_str)
        })
        .unwrap_or("unhealthy")
        .to_owned();

    Err(HealthzError::Unhealthy {
        url: response.url,
        status_code: response.status_code,
        detail,
    })
}

fn duration_to_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Fetches the broker's `/healthz` endpoint and parses its JSON body within `timeout`.
///
/// Loopback proxies are disabled via `.no_proxy()` so proxy environment variables cannot stall
/// localhost health checks.
pub async fn fetch_healthz(
    bind_addr: SocketAddr,
    timeout: Duration,
) -> Result<HealthzResponse, HealthzError> {
    let url = healthz_url(bind_addr);
    let timeout_ms = duration_to_ms(timeout);
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .no_proxy()
        .build()
        .map_err(|err| HealthzError::Unreachable {
            url: url.clone(),
            message: err.to_string(),
        })?;

    let resp = client.get(&url).send().await.map_err(|err| {
        if err.is_timeout() {
            HealthzError::TimedOut {
                url: url.clone(),
                timeout_ms,
            }
        } else {
            HealthzError::Unreachable {
                url: url.clone(),
                message: err.to_string(),
            }
        }
    })?;

    let status_code = resp.status().as_u16();
    let body = resp.json::<serde_json::Value>().await.map_err(|err| {
        if err.is_timeout() {
            HealthzError::TimedOut {
                url: url.clone(),
                timeout_ms,
            }
        } else {
            HealthzError::InvalidJson {
                url: url.clone(),
                status_code,
                message: err.to_string(),
            }
        }
    })?;

    Ok(HealthzResponse {
        url,
        status_code,
        body,
    })
}

/// Fetches `/healthz` within `timeout` and validates that the broker is healthy.
pub async fn probe_healthz(
    bind_addr: SocketAddr,
    timeout: Duration,
) -> Result<HealthzResponse, HealthzError> {
    let response = fetch_healthz(bind_addr, timeout).await?;
    validate_healthz_response(response)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::get;
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn healthz_url_formats_ipv4_socket_addr() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 7337);
        assert_eq!(healthz_url(addr), "http://127.0.0.1:7337/healthz");
    }

    #[test]
    fn validate_healthz_response_accepts_ok_and_rejects_unhealthy() {
        let ok = HealthzResponse {
            url: "http://127.0.0.1:7337/healthz".to_owned(),
            status_code: 200,
            body: serde_json::json!({ "status": "ok", "active_sessions": 1 }),
        };
        assert!(validate_healthz_response(ok).is_ok());

        let degraded = HealthzResponse {
            url: "http://127.0.0.1:7337/healthz".to_owned(),
            status_code: 503,
            body: serde_json::json!({ "status": "degraded", "error": "sqlite busy" }),
        };
        assert_eq!(
            validate_healthz_response(degraded),
            Err(HealthzError::Unhealthy {
                url: "http://127.0.0.1:7337/healthz".to_owned(),
                status_code: 503,
                detail: "sqlite busy".to_owned(),
            })
        );

        let non_ok_200 = HealthzResponse {
            url: "http://127.0.0.1:7337/healthz".to_owned(),
            status_code: 200,
            body: serde_json::json!({ "status": "starting" }),
        };
        assert_eq!(
            validate_healthz_response(non_ok_200),
            Err(HealthzError::Unhealthy {
                url: "http://127.0.0.1:7337/healthz".to_owned(),
                status_code: 200,
                detail: "starting".to_owned(),
            })
        );
    }

    #[tokio::test]
    async fn probe_healthz_succeeds_against_healthy_server() {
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

        let resp = probe_healthz(addr, Duration::from_millis(300))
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

        let err = probe_healthz(addr, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert!(matches!(err, HealthzError::Unreachable { .. }));
    }

    #[tokio::test]
    async fn probe_healthz_returns_unhealthy_on_503() {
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

        let err = probe_healthz(addr, Duration::from_millis(300))
            .await
            .unwrap_err();
        assert_eq!(
            err,
            HealthzError::Unhealthy {
                url: healthz_url(addr),
                status_code: 503,
                detail: "db locked".to_owned(),
            }
        );

        server.abort();
    }

    #[tokio::test]
    async fn probe_healthz_times_out_when_server_stalls() {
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
        let err = probe_healthz(addr, Duration::from_millis(120))
            .await
            .unwrap_err();
        let elapsed = started.elapsed();

        assert_eq!(
            err,
            HealthzError::TimedOut {
                url: healthz_url(addr),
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
