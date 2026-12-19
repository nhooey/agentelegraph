---
state: proposed
needs:
  - uniform-query-and-piggyback
touches:
  - src/protocol/http.rs
  - src/server/http.rs
  - src/client/mod.rs
observed-commit: 9c9f6b6
---

# Uniform HTTP POST /query endpoint and client

## Observed state

`src/server/http.rs` mounts `/healthz`, `GET /sessions`, `GET /messages`, `GET /messages/{id}`, `GET /activity`, `POST /sessions/register`, `POST /messages/send`, `POST /messages/wait`, `POST /messages/revoke`, `POST /messages/{id}/status`, and `POST /waiters/cancel` alongside the Streamable HTTP MCP router.
`src/protocol/http.rs` defines `SessionSummaryDto` and `SessionsResponse` exclusively for `GET /sessions`, and `BrokerClient` in `src/client/mod.rs` calls separate ad-hoc read routes instead of one uniform query endpoint.

## Desired state

- `src/server/http.rs` mounts `POST /query` (consolidating `GET /sessions`, `GET /messages`, and `GET /activity` while enforcing caller auth headers whenever message bodies are requested), accepting the shared typed `Query` JSON payload and returning `200 OK` with `QueryResponse` (or `400 Bad Request` with `ApiErrorResponse` on invalid filter bounds / malformed JSON, `401`/`403` on unauthorized message-body reads, and `503 Service Unavailable` on storage errors).
- `GET /healthz`, `POST /sessions/register`, `POST /messages/send`, `POST /messages/wait`, `POST /messages/revoke`, `POST /messages/{id}/status`, and `POST /waiters/cancel` stay mounted unchanged.
- `src/protocol/http.rs` re-exports or wraps the shared `Query` / `QueryResponse` DTOs from `src/core/query.rs` with zero `SessionSummaryDto` or `SessionsResponse` types.
- `BrokerClient` in `src/client/mod.rs` exposes `client.query(&Query)` sending `POST /query` with a JSON body and deserializing `QueryResponse`.

## Transition

- Remove `SessionSummaryDto` and `SessionsResponse` from `src/protocol/http.rs` and expose the shared `Query` / `QueryResponse` wire types.
- Replace `.route("/sessions", get(sessions_handler))` (and consolidate the read-only `GET /messages` and `GET /activity` query handlers) with `.route("/query", post(query_handler))` in `src/server/http.rs`, returning `400` on `DomainError` validation failures and enforcing session auth on message-body queries.
- Replace `BrokerClient::sessions` with `BrokerClient::query` in `src/client/mod.rs`.
- Add HTTP integration tests covering `POST /query` across `sessions`, `messages`, `threads`, and `summary` views, `400` validation errors, auth enforcement on message bodies, and non-destructive peek invariants.
