---
state: proposed
needs: []
touches:
  - src/lib.rs
  - src/healthz.rs
  - src/client/mod.rs
  - src/cli/mod.rs
  - src/cli/status.rs
  - src/cli/launch/mod.rs
  - tests/launch_cli.rs
observed-commit: 98a6b0c
---

# Unify healthz probing into BrokerClient

## Observed state

`/healthz` HTTP probing is split across two overlapping modules:

- `src/healthz.rs` (324 lines, re-exported in `src/lib.rs`) defines `DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS`, `DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS`, `EXIT_BROKER_UNAVAILABLE`, `HealthzResponse`, `HealthzError`, `healthz_url`, `validate_healthz_response`, `fetch_healthz`, and `probe_healthz` using an untyped `serde_json::Value` body.
- `src/client/mod.rs` already implements `BrokerClient::healthz`, `BrokerClient::wait_for_healthz`, `HealthzReply` (typed over `protocol::http::HealthResponse`), and `BrokerClientError` with identical `.no_proxy()` and timeout handling.

Only four call sites still import `agentelegraph::healthz`: `src/cli/mod.rs` (`DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS`), `src/cli/status.rs` (`DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS`), `src/cli/launch/mod.rs` (`EXIT_BROKER_UNAVAILABLE`, `probe_healthz`), and `tests/launch_cli.rs` (`EXIT_BROKER_UNAVAILABLE`).

## Desired state

- `src/client/mod.rs` owns `DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS`, `DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS`, and `EXIT_BROKER_UNAVAILABLE`, plus a `BrokerClientError::Unhealthy { url, status_code, detail }` variant (or `probe_healthz()` method returning `Result<HealthzReply, BrokerClientError>`) that validates `reply.is_healthy()` using typed `HealthResponse` fields (`error` / `status`).
- `BrokerClient::probe_healthz(&self) -> Result<HealthzReply, BrokerClientError>` (and a convenience `BrokerClient::probe_socket_healthz(bind_addr, timeout)` if ergonomic for `launch`) replaces `healthz::probe_healthz`, preserving exact timeout, unreachable, invalid-JSON, and `503`/non-`ok` unhealthy semantics.
- `src/cli/mod.rs`, `src/cli/status.rs`, `src/cli/launch/mod.rs`, and `tests/launch_cli.rs` import the constants and probe method from `agentelegraph::client`.
- `src/healthz.rs` is deleted and `pub mod healthz;` is removed from `src/lib.rs`, removing ~240–280 lines of duplicated HTTP client and test boilerplate while porting the `/healthz` validation and timeout unit tests into `src/client/mod.rs`.

## Transition

- Move `DEFAULT_LAUNCH_HEALTHZ_TIMEOUT_MS`, `DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS`, and `EXIT_BROKER_UNAVAILABLE` into `src/client/mod.rs`.
- Add `BrokerClientError::Unhealthy { url, status_code, detail }` and `BrokerClient::probe_healthz(&self)` in `src/client/mod.rs` using `HealthzReply::is_healthy()` and `HealthResponse` error/status fields.
- Update `src/cli/mod.rs`, `src/cli/status.rs`, `src/cli/launch/mod.rs`, and `tests/launch_cli.rs` to import from `agentelegraph::client` and call `BrokerClient::probe_healthz`.
- Port the `src/healthz.rs` unit tests (healthy 200, closed port, 503 degraded, non-`ok` 200, timeout stall) into `src/client/mod.rs`, delete `src/healthz.rs`, and remove `pub mod healthz;` from `src/lib.rs`.
- Run `cargo test` and verify `cli::launch`, `status`, `client`, and `tests/launch_cli.rs` pass with identical exit code `69` (`EXIT_BROKER_UNAVAILABLE`) behavior.
