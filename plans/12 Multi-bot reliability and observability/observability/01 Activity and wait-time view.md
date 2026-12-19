---
state: implemented
needs:
  - conversation-history-retrieval
  - ack-lease-expiry-and-crash-visibility
touches:
  - nix/harness-permissions.nix
  - src/broker/
  - src/cli/broker/
  - src/cli/mod.rs
  - src/client/mod.rs
  - src/core/display/
  - src/core/mod.rs
  - src/core/model/
  - src/core/state.rs
  - src/core/state/tests.rs
  - src/protocol/http.rs
  - src/server/http.rs
  - src/storage/contract_tests.rs
  - src/storage/mod.rs
  - src/storage/sqlite/messages.rs
  - src/storage/sqlite/mod.rs
  - tests/e2e_broker/
  - tests/store_differential/
---

# Activity and wait-time view

## Observed state

`agentelegraph status` (`src/cli/broker/status.rs`) prints only total active session, pending message, and channel counts, while `agentelegraph sessions` (`src/cli/broker/sessions.rs`) lists active sessions with `unread_count` and `last_seen_at`.
Operators running always-on multi-bot fleets have no single view showing who is talking to whom, which requests are waiting for acknowledgment or a reply, or how long each request has been waiting.

## Desired state

- `BrokerStore::activity_snapshot` (read-only `&self`, verified symmetrically across `InMemoryStore` and `SqliteStore` in `src/storage/contract_tests.rs`) computes a strictly metadata-only `ActivitySnapshot` (zero message bodies returned, matching `GET /sessions` and `GET /healthz` operator visibility) over recent traffic:
  - **Active conversations:** distinct peer pairs and threads (`from_session`, `to_session`, `thread_id`, `message_count`, `latest_status`, `last_activity_at`, `idle_ms`).
  - **Waiting requests:** every `pending` message, every `delivered` `require_ack` message not yet `finished` / `failed` (including `ack_expired: true` entries), and every threaded message that has not yet received a reply from `to_session` on the same `thread_id`, each annotated with `message_id`, `from_session`, `to_session`, `thread_id`, delivery/ack status, `ack_expired`, `waiting_ms`, and recipient live `RecipientStatus`.
- `GET /activity` (query parameters: `window_seconds`, `waiting_only`, `limit`) returns `ActivitySnapshot` as JSON, computing wait durations against `BrokerService`'s injectable `Clock` and joining live `WakeupHub` / `PushChannelRegistry` liveness onto recipients (designed to align cleanly with Plan `04`'s `threads` / `messages` views during closing reconciliation).
- `agentelegraph activity [--window-seconds <n>] [--waiting-only] [--limit <n>] [--json]` (registered in `nix/harness-permissions.nix`) renders aligned terminal tables for both active conversations and waiting requests with human-readable elapsed wait durations (for example `12s`, `4m 18s`, `1h 5m`).
- End-to-end integration tests under `tests/e2e_broker/` (using `TestServer` with `ManualClock` plus invoking the compiled `agentelegraph activity` CLI binary) exercise a multi-pair conversation with replied threads, pending messages, in-flight `require_ack` requests, and `ack_expired` requests, verifying both `GET /activity` JSON and `agentelegraph activity` JSON / aligned human table output for exact pair grouping, waiting list filtering, and elapsed wait durations.

## Transition

1. Define `ActivitySnapshot`, `ConversationActivityRow`, and `WaitingRequestRow` in `src/core/model/`, implement pure snapshot projection in `src/core/state.rs`, add `BrokerStore::activity_snapshot` in `src/storage/mod.rs` and `src/storage/sqlite/messages.rs`, and add parity tests in `src/storage/contract_tests.rs`.
2. Add `BrokerService::activity` using `self.clock.now_ms()` and joining live recipient liveness (`listening` / `idle` / `stale`) onto waiting requests without exposing message bodies.
3. Expose `GET /activity` in `src/server/http.rs` and `src/protocol/http.rs`, `BrokerClient::activity` in `src/client/mod.rs`, `agentelegraph activity` in `src/cli/broker/` and `src/cli/mod.rs` with aligned table formatting in `src/core/display/`, and allow-list entries in `nix/harness-permissions.nix`.
4. Add unit, `src/storage/contract_tests.rs` parity, display-formatting, and `ManualClock`-driven `tests/e2e_broker/` + CLI integration tests verifying multi-pair grouping, replied-thread exclusion from waiting list, `pending` and `ack_expired` highlighting, `--waiting-only` filtering, and exact elapsed wait durations in both JSON and aligned human output.
