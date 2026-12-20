---
state: implemented
needs:
  - uniform-query-and-piggyback
touches:
  - src/protocol/http.rs
  - src/server/http.rs
  - src/client/mod.rs
  - src/storage/sqlite/query/messages.rs
---

# Uniform HTTP POST /query endpoint and client

## Observed state

`src/server/http.rs` mounts `/healthz`, `GET /sessions`, `GET /messages`, `GET /messages/{id}`, `GET /activity`, `POST /sessions/register`, `POST /messages/send`, `POST /messages/wait`, `POST /messages/revoke`, `POST /messages/{id}/status`, and `POST /waiters/cancel` alongside the Streamable HTTP MCP router.
`src/protocol/http.rs` defines `SessionSummaryDto` and `SessionsResponse` exclusively for `GET /sessions`, and `BrokerClient` in `src/client/mod.rs` calls separate ad-hoc read routes instead of one uniform query endpoint.

## Desired state

- `src/server/http.rs` mounts `POST /query` alongside existing management routes, accepting the shared typed `Query` JSON payload and returning `200 OK` with `CommandEnvelope<QueryResponse>` (or `400 Bad Request` with `ApiErrorResponse` on invalid filter bounds / malformed JSON, `401`/`403` on unauthorized or cross-pair message-body reads, and `503 Service Unavailable` on storage errors).
- `GET /healthz`, `POST /sessions/register`, `POST /messages/send`, `POST /messages/wait`, `POST /messages/revoke`, `POST /messages/{id}/status`, and `POST /waiters/cancel` stay mounted unchanged.
- `src/protocol/http.rs` re-exports the shared `Query`, `QueryResponse`, `CommandEnvelope`, and `CallerAwareness` DTOs from `src/core/query/`.
- `BrokerClient` in `src/client/mod.rs` exposes `client.query(&Query)` and `client.query_with_auth(&Query, Option<&str>, Option<&str>)` sending `POST /query` with a JSON body and optional auth headers and deserializing `CommandEnvelope<QueryResponse>`.
- Legacy `GET /sessions`, `GET /messages`, `GET /activity`, `SessionSummaryDto`, `SessionsResponse`, and `BrokerClient::sessions` remain mounted until `uniform-query-cli` and `plugins-hooks-docs-and-tests` migrate and retire them.

## Transition

- Re-export `Query`, `QueryResponse`, `CommandEnvelope`, and `CallerAwareness` from `src/protocol/http.rs` while keeping `SessionSummaryDto` and `SessionsResponse` intact until downstream retirement.
- Mount `.route("/query", post(query_handler))` in `src/server/http.rs` with `400` validation errors, `401` header authentication enforcement for message-body reads and optional supplied credentials, `403` rejection of foreign pair body filters, and SQL-level participant scoping in `src/storage/sqlite/query/messages.rs`.
- Add `BrokerClient::query` and `BrokerClient::query_with_auth` in `src/client/mod.rs` while keeping `BrokerClient::sessions` intact until downstream retirement.
- Add HTTP and client tests covering `POST /query` across `sessions`, `messages`, `threads`, and `summary` views, `400` validation errors, `401`/`403` auth and participant-scoping enforcement on message bodies, piggybacked `caller_awareness`, `exclude_self`, and non-destructive peek invariants.
