---
state: proposed
needs:
  - uniform-query-and-piggyback
touches:
  - src/protocol/http.rs
  - src/server/http.rs
  - src/client/mod.rs
observed-commit: 98a6b0c
---

# Uniform HTTP POST /query endpoint and client

## Observed state

`src/server/http.rs` mounts `/healthz`, `GET /sessions`, and `POST /waiters/cancel` alongside the Streamable HTTP MCP router.
`src/protocol/http.rs` defines `SessionSummaryDto` and `SessionsResponse` exclusively for `GET /sessions`, and `BrokerClient` in `src/client/mod.rs` only calls `GET /sessions`, with no HTTP endpoint to query messages, threads, summaries, or filtered sessions.

## Desired state

- **Breaking HTTP consolidation:** `src/server/http.rs` replaces `GET /sessions` with `POST /query` accepting the shared typed `Query` JSON payload and returning `200 OK` with `QueryResponse` (or `400 Bad Request` with `ApiErrorResponse` on invalid filter bounds / malformed JSON, and `503 Service Unavailable` on storage errors).
- `GET /healthz` and `POST /waiters/cancel` remain mounted unchanged.
- `src/protocol/http.rs` removes `SessionSummaryDto` and `SessionsResponse` and re-exports or wraps the shared `Query` / `QueryResponse` DTOs from `src/core/query.rs`.
- `BrokerClient` in `src/client/mod.rs` replaces `client.sessions()` with `client.query(&Query)` sending `POST /query` with a JSON body and deserializing `QueryResponse`.

## Transition

- Remove `SessionSummaryDto` and `SessionsResponse` from `src/protocol/http.rs` and expose the shared `Query` / `QueryResponse` wire types.
- Replace `.route("/sessions", get(sessions_handler))` with `.route("/query", post(query_handler))` in `src/server/http.rs`, returning `400` on `DomainError` validation failures.
- Replace `BrokerClient::sessions` with `BrokerClient::query` in `src/client/mod.rs`.
- Add HTTP integration tests covering `POST /query` across `sessions`, `messages`, `threads`, and `summary` views, `400` validation errors, and non-destructive peek invariants.
