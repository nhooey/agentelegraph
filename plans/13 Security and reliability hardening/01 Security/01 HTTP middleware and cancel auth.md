---
state: implemented
touches:
  - Cargo.toml
  - src/server/http.rs
  - src/broker/cancel.rs
  - src/protocol/http.rs
  - src/client/mod.rs
  - src/cli/broker/cancel_waiter.rs
  - src/config/model.rs
  - src/config/validate.rs
  - config/defaults.yaml
  - config/schema.yaml
  - src/core/model/ids.rs
  - src/launch/pty/cancel.rs
  - src/proxy/transport.rs
  - tests/integration/e2e_broker/lifecycle.rs
  - tests/integration/e2e_broker/cancellation.rs
observed-commit: d0c971c
---

# Shared HTTP security middleware, Tailscale allowed hosts, and cancel authentication

## Observed state

All seven Axum management `POST` routes in `src/server/http.rs` parse raw `body: Bytes` with `serde_json::from_slice` without checking `Content-Type: application/json`, `Host`, or `Origin`, `mcp_service` mounted via `.fallback_service` bypasses `axum::extract::DefaultBodyLimit` while leaving `rmcp`'s `allowed_hosts` hardcoded to loopback (`403` on Tailscale/non-loopback `server.host`) and `allowed_origins` empty (which disables origin checks inside `rmcp 2.1.0`), `MessageBody` and `SendMessageParams::metadata` have no size/entry bounds, and `POST /waiters/cancel` (`src/broker/cancel.rs`) accepts unauthenticated `clean_exit: true` and `all: true` requests (enabling 2-request session takeover, history exfiltration, and unwanted `wake_command` cancellation triggers).

## Desired state

- A shared `axum::extract::Json<T>` wrapper (converting extraction rejections into `ApiErrorResponse`), `axum::middleware::from_fn_with_state` security middleware, and `tower_http::limit::RequestBodyLimitLayer::new` (promoted from already-pinned `tower-http 0.6.11` in `Cargo.toml`) validate `Host` against the configured allow-list, reject any non-empty `Origin` not listed in `server.allowed_origins` (failing closed even when empty), enforce `Content-Type: application/json` on JSON `POST` routes, and bound request body sizes across every route including `/mcp`.
- `build_mcp_server_config` calls `StreamableHttpServerConfig::with_allowed_hosts` from loopback hosts, `config.server.host`, and optional `server.allowed_hosts` (and calls `with_allowed_origins` when configured) so documented Tailscale and WireGuard non-loopback `server.host` deployments succeed on `/mcp`.
- `MessageBody::parse` (`src/core/model/ids.rs`) and `SendMessageParams::metadata` enforce explicit maximum byte and entry/key/value bounds, returning `400 Bad Request` on oversized payloads.
- `POST /waiters/cancel` authenticates scoped `session_id` and `clean_exit: true` requests via `session_secret` (JSON body or `X-Agentelegraph-Session-*` headers) and gates `all: true` behind an optional operator admin token (`server.admin_token_env` / `server.admin_token_file`), with `BrokerClient`, `agentelegraph cancel-waiter`, `src/launch/pty/cancel.rs`, and `src/proxy/transport.rs` forwarding cached credentials.

### Check

- Integration tests in `tests/integration/e2e_broker/lifecycle.rs` and `cancellation.rs` confirm unauthenticated `POST /waiters/cancel` (`clean_exit: true` and `all: true`) returns `401`/`403`, authenticated cancel succeeds, `text/plain` `POST` and disallowed `Origin` / `Host` headers fail closed (even with empty `server.allowed_origins`), non-loopback `Host` matching `server.host` or `server.allowed_hosts` succeeds on `/mcp`, and oversized `/mcp` (`413 Payload Too Large`) or `metadata` payloads are rejected.
- `cargo test --workspace` and `agentelegraph config schema` parity tests pass with `server.allowed_hosts`, `server.allowed_origins`, and optional admin-token fields documented in `config/defaults.yaml` and `config/schema.yaml`.

## Transition

1. Promote pinned `tower-http` (`features = ["limit"]`) in `Cargo.toml`, add `server.allowed_hosts`, `server.allowed_origins`, and optional admin-token fields to `src/config/model.rs`, `src/config/validate.rs`, `config/defaults.yaml`, and `config/schema.yaml`, and add payload size/entry caps in `src/core/model/ids.rs` and `src/protocol/http.rs`.
2. Add the shared `Json<T>` extractor wrapper, `axum::middleware::from_fn_with_state` `Host`/`Origin` middleware, and router-wide `RequestBodyLimitLayer::new` in `src/server/http.rs`, wire `with_allowed_hosts`/`with_allowed_origins` into `build_mcp_server_config`, and replace raw `body: Bytes` parsing across all seven `POST` handlers.
3. Require verified `session_secret` (for `session_id` / `clean_exit: true`) and operator admin token (for `all: true`) in `src/broker/cancel.rs` and `src/server/http.rs`, then update `BrokerClient`, `src/cli/broker/cancel_waiter.rs`, `src/launch/pty/cancel.rs`, and `src/proxy/transport.rs` to supply credentials.
4. Add HTTP security, Tailscale `Host`, oversized-body, and authenticated cancel regression tests in `tests/integration/e2e_broker/lifecycle.rs` and `cancellation.rs`.
