# Decisions — Security and reliability hardening

## Reuse and dependency verification

Every non-trivial sub-capability was verified live against the pinned Rust `1.99.1` toolchain (edition 2024), `Cargo.lock`, installed crate sources, local `src/util/` modules, and Bun/Node standard APIs:

| Sub-capability | Tier | Pinned library / tool | Verified public API entry point |
| --- | --- | --- | --- |
| Advisory file locking for local credential store | Tier 1 (Native / built-in) | Rust `std` (`rustc 1.99.1`) | `std::fs::File::lock`, `std::fs::File::lock_shared`, `std::fs::File::try_lock`, `std::fs::File::unlock` |
| Atomic `0o600` file writes and `0o700` directories | Tier 2 (Local / estate) | `agentelegraph::util::fs` (`tempfile 3.27.0`) | `crate::util::fs::ensure_owner_only_dir`, `crate::util::fs::write_owner_only_atomic` |
| Executable `PATH` lookup in `push-bridge` | Tier 2 (Local / estate) | `agentelegraph::util::path` (`which 8.0.7`) | `crate::util::path::find_on_path`, `crate::util::path::find_on_path_in` |
| Shared 6-tool `PreToolUse` patcher and unified credential store | Tier 3 (Shared internal unit) | `agentelegraph::hooks` | `src/hooks/state_store.rs` and `src/hooks/patch.rs` (built atop Tier 1 `std::fs::File::lock` and Tier 2 `crate::util::fs`) |
| Router-wide request body limit covering `/mcp` `.fallback_service` | Tier 4 (Third-party, pinned in `Cargo.lock`) | `tower-http 0.6.11` (`limit` feature) | `tower_http::limit::RequestBodyLimitLayer::new` |
| Strict `Content-Type: application/json` extraction | Tier 4 (Third-party, direct dep) | `axum 0.8.9` | `axum::extract::Json<T>` via shared `FromRequest` wrapper returning `ApiErrorResponse` |
| MCP `Host` and `Origin` allow-list configuration | Tier 4 (Third-party, direct dep) | `rmcp 2.1.0` | `rmcp::transport::streamable_http_server::tower::StreamableHttpServerConfig::{with_allowed_hosts, with_allowed_origins}` |
| Re-registering Claude MCP push channels after broker restart restore | Tier 4 (Third-party, direct dep) | `rmcp 2.1.0` | `rmcp::ServerHandler::on_initialized`, `rmcp::transport::streamable_http_server::SessionRestoreMarker`, `rmcp::transport::streamable_http_server::session::store::SessionStore` |
| Validating deserialization for core ID and timestamp newtypes | Tier 4 (Third-party, direct dep) | `serde 1.0.229` (`derive`) | `#[serde(try_from = "i64")]` / `#[serde(try_from = "String")]` with `core::convert::TryFrom` |
| Single-transaction alert and broadcast batches | Tier 4 (Third-party, direct dep) | `rusqlite 0.38.0` | `rusqlite::Connection::transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)` |
| Forward `since_id` primary-key sort order | Tier 4 (Third-party, direct dep) | `sea-query 1.0.2` | `sea_query::SelectStatement::order_by(..., sea_query::Order::Asc)` |
| Non-blocking `LocalEventBridge` push fanout | Tier 4 (Third-party, direct dep) | `tokio 1.54.1` (`sync`, `time`) | `tokio::sync::mpsc::Sender::try_send`, `tokio::time::timeout` |
| Unix `SIGTERM` clean shutdown in `push-bridge` | Tier 4 (Third-party, direct dep) | `tokio 1.54.1` (`signal`) | `tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())` |
| `mcp-proxy` connect, TCP keep-alive, and SSE idle read timeouts | Tier 4 (Third-party, direct dep) | `reqwest 0.12.28` | `reqwest::ClientBuilder::{connect_timeout, tcp_keepalive, read_timeout}` |
| Comma-delimited `--exclude-sessions` CLI selector | Tier 4 (Third-party, direct dep) | `clap 4.6.10` (`derive`) | `#[arg(value_delimiter = ',')]` (`clap::Arg::value_delimiter`) |
| OpenCode URL parsing, bounded subprocesses, and `0o600` disk state | Tier 1 (Native / built-in) | Bun / Node standard APIs | `new URL(raw).origin`, `AbortSignal.timeout(500)`, `Bun.spawn`, `node:fs` (`writeFileSync`, `chmodSync(..., 0o600)`, `renameSync`) |
| Router-wide fail-closed `Origin` check and `/mcp` body-drop tracking | Tier 5 (Thin adapter over Tier 4 `axum 0.8.9`) | `axum 0.8.9` | `axum::middleware::from_fn_with_state`, `axum::middleware::Next`, `axum::body::Body` drop wrapper |

### Explicit compromise disclosures (Tier 4 promotion and Tier 5 thin adapters)

- **Promoting `tower-http 0.6.11` (`limit` feature) from transitive to direct dependency:** Live inspection of `axum-core 0.5.6` (`src/extract/default_body_limit.rs:15-43`) confirms `axum::extract::DefaultBodyLimit` only instructs `FromRequest` extractors and does not cap raw `http_body::Body` consumption inside `.fallback_service` (`rmcp`'s `StreamableHttpService`); promoting already-pinned `tower-http 0.6.11` adds zero lockfile churn while capping every route uniformly with `RequestBodyLimitLayer::new`.
- **Thin Tier 5 Axum middleware for fail-closed `Origin` validation:** Live inspection of `rmcp 2.1.0` (`src/transport/streamable_http_server/tower.rs:347-349`) confirms `origin_is_allowed` returns `true` whenever `allowed_origins` is empty, leaving default deployments vulnerable to browser CSRF unless an outer `axum::middleware::from_fn_with_state` layer rejects non-empty `Origin` headers outside `server.allowed_origins` across both Axum routes and `/mcp`.
- **Thin Tier 5 `/mcp` response-body drop wrapper:** Live inspection of `rmcp 2.1.0` (`session/local.rs:277-280`) confirms `LocalSessionWorker` runs `call_tool` detached from HTTP response drops and `CachedTx::cache_and_send` ignores closed-receiver send errors (`let _ = self.tx.send(message).await`); a thin drop-tracking `http_body::Body` wrapper in `src/server/http.rs` closes both leaks cleanly without forking `rmcp`.
- **Tier 1 `std::fs::File::lock` over `rustix::fs::flock` or `fs2`:** Live compile verification against local `rustc 1.99.1` confirms `std::fs::File::{lock, lock_shared, try_lock, unlock}` is stabilized in `std`, avoiding any extra crate or `rustix/fs` feature while working cross-platform.

## Authentication for `POST /waiters/cancel`

- **Decision:** Require `session_secret` (in the JSON body or `X-Agentelegraph-Session-*` headers) for scoped `session_id` cancellation and `clean_exit: true`, and gate `all: true` behind an explicit operator admin token configured via `server.admin_token_env` / `server.admin_token_file` (disabled by default when unset).
- **Drivers:** Stops the 2-request session takeover and history exfiltration attack (`P0-01`), prevents unauthenticated cancellation of permanent identities configured with `wake_command`, and preserves operator emergency sweeps when explicitly configured.

### Alternatives Considered

- **Restrict `POST /waiters/cancel` to loopback peer IPs only:** Rejected because another local user process or a browser CSRF request still arrives from `127.0.0.1`, and Tailscale/WireGuard clients legitimately call the broker over non-loopback interfaces.
- **Add a Unix domain socket strictly for management endpoints:** Rejected for `v0.2.1` because it introduces a second transport, plist wiring, and client discovery path when `session_secret` already exists on every client caller (`pty/cancel.rs`, `mcp-proxy`, and `cli/broker/cancel_waiter.rs`).
- **Delete `all: true` completely:** Rejected because operators debugging wedged local fleets still benefit from an opt-in authenticated sweep without restarting the broker.

## Session ownership epoch (`session_epoch`) over storing secrets in `mcp_sessions`

- **Decision:** Add a monotonic `INTEGER NOT NULL DEFAULT 1` `session_epoch` column to `sessions` and `mcp_sessions` in migration `0015_session_epoch.sql`, increment `session_epoch` on create, reclaim, and static-identity takeover, store `(SessionId, u64)` in `BrokerMcpHandler.bound_session`, and delete superseded `mcp_sessions` rows on reclaim or takeover.
- **Drivers:** Eliminates stale `bound_session` ownership bypasses (`P0-02`) with O(1) integer comparisons, avoids duplicating session secrets into a second SQLite table, and remains coherent with dormant static-identity seeding from `wake_command` (preserving the same epoch when a dormant seeded identity registers with its matching static secret).

### Alternatives Considered

- **Store SHA-256 hashes of `session_secret` in `mcp_sessions`:** Rejected because static-identity takeover keeps the same static secret while invalidating the prior live connection; a secret hash would fail to distinguish pre-takeover and post-takeover connections, whereas a monotonic epoch catches both reclaims and static takeovers.
- **Invalidate `bound_session` in memory only:** Rejected because `BrokerMcpSessionStore` restores `mcp_sessions` across broker restarts, so ownership epochs must persist in SQLite.

## Reserving `BROKER_SYSTEM_SESSION_ID` and synthetic alert metadata

- **Decision:** Keep `BROKER_SYSTEM_SESSION_ID = "agentelegraph"` for wire and historical database compatibility, forbid user `register` calls from registering `BROKER_SYSTEM_SESSION_ID`, reject reserved metadata keys (`agentelegraph.*`, `from_session`, `to_session`, `message_id`, `thread_id`, `created_at_ms`) in `send_message`, insert user metadata before trusted envelope keys in `build_mcp_channel_notification`, and require `msg.from_session == BROKER_SYSTEM_SESSION_ID` inside `is_unread_timeout_alert`, `is_ack_timeout_alert`, and `is_broker_alert`.
- **Drivers:** Preserves compatibility with existing SQLite alert rows, CLI cards, tests, and `BrokerWakeProbe` while making alert forgery and Claude channel sender spoofing impossible (`P0-06`).
- **Launcher collision note:** When defaulting a session name from repository basename `"agentelegraph"`, harness launch helpers append a deterministic suffix (for example `"agentelegraph-dev"`) or fall back cleanly so contributors working inside this repository never collide with the reserved system ID.

### Alternatives Considered

- **Rename `BROKER_SYSTEM_SESSION_ID` to `"__agentelegraph_broker__"`:** Rejected because already-persisted alert rows in upgraded SQLite databases carry `from_session = "agentelegraph"`, which would require a backfill migration and break external log/alert parsers expecting `"agentelegraph"`.
- **Check only `metadata["agentelegraph.kind"]` while blocking user `agentelegraph.*` keys:** Rejected because keeping `"agentelegraph"` registerable still allows a peer registered as `"agentelegraph"` to match `from_session = caller` on every synthetic alert and revoke pending alerts.

## Durable `push-bridge` delivery via local state-dir retry outbox

- **Decision:** Persist drained payloads atomically into an owner-only (`0o600`) per-conversation retry outbox under `state_dir` via `crate::util::fs::write_owner_only_atomic` before invoking `agentapi send-message`, removing the entry only after `agentapi` succeeds and replaying any leftover outbox entries on the next poll cycle or restart, alongside Unix `SIGTERM` shutdown wiring.
- **Drivers:** Prevents permanent message loss when `agentapi` errors, times out, or receives `SIGTERM` (`P0-11`) without requiring a new broker-side two-phase commit protocol or exposing a non-atomic peek-then-drain window that could duplicate messages across concurrent bridge restarts.

### Alternatives Considered

- **Peek pending messages via `POST /query` and drain only after `agentapi` succeeds:** Rejected because `POST /messages/wait` drains all pending messages rather than a specific message ID list; messages arriving between peek and drain would be consumed without being forwarded.
- **Add per-message delivery-ack commit RPCs strictly for `push-bridge`:** Rejected as over-engineered when `push-bridge` already owns a local `state_dir` and can replay failed forwards idempotently on restart.
