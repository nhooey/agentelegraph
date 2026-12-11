---
state: proposed
needs:
  - uniform-query-and-piggyback
touches:
  - src/protocol/http.rs
  - src/server/http.rs
  - src/client/mod.rs
observed-commit: d98b8ae
---

# Uniform HTTP POST /query endpoint and client

## Observed state

`src/server/http.rs` mounts `/healthz`, `GET /sessions`, and `POST /waiters/cancel` alongside the Streamable HTTP MCP router.
`src/protocol/http.rs` defines `SessionSummaryDto` and `SessionsResponse` exclusively for `GET /sessions`, and `BrokerClient` in `src/client/mod.rs` only calls `GET /sessions`, with no HTTP endpoint to query messages, threads, summaries, or filtered sessions.

## Desired state

- `src/server/http.rs` mounts `POST /query` (with zero legacy `GET /sessions` route), accepting the shared typed `Query` JSON payload and returning `200 OK` with `QueryResponse` (or `400 Bad Request` with `ApiErrorResponse` on invalid filter bounds / malformed JSON, and `503 Service Unavailable` on storage errors).
- `GET /healthz` and `POST /waiters/cancel` remain mounted unchanged.
- `src/protocol/http.rs` re-exports or wraps the shared `Query` / `QueryResponse` DTOs from `src/core/query.rs` with zero `SessionSummaryDto` or `SessionsResponse` types.
- `BrokerClient` in `src/client/mod.rs` exposes `client.query(&Query)` sending `POST /query` with a JSON body and deserializing `QueryResponse`.

## Transition

- Remove `SessionSummaryDto` and `SessionsResponse` from `src/protocol/http.rs` and expose the shared `Query` / `QueryResponse` wire types.
- Replace `.route("/sessions", get(sessions_handler))` with `.route("/query", post(query_handler))` in `src/server/http.rs`, returning `400` on `DomainError` validation failures.
- Replace `BrokerClient::sessions` with `BrokerClient::query` in `src/client/mod.rs`.
- Add HTTP integration tests covering `POST /query` across `sessions`, `messages`, `threads`, and `summary` views, `400` validation errors, and non-destructive peek invariants.
