---
state: proposed
needs: []
touches:
  - docs/storage-plugin-protocol.md
  - src/storage/protocol.rs
observed-commit: f78fe5c
---

# Storage plugin wire contract

## Observed state

`agentelegraph` defines storage operations solely as an in-process Rust trait `BrokerStore` (`src/storage/mod.rs`) implemented by `InMemoryStore` and `SqliteStore`.
No wire schema, framing specification, or serialization boundary exists for running an external storage engine out of process.

## Desired state

- External storage plugins communicate over versioned newline-delimited JSON-RPC 2.0 (NDJSON) on `stdin` and `stdout`, reserving `stderr` exclusively for plugin diagnostics.
- The JSON-RPC 2.0 wire schema is strictly host-language-agnostic, using canonical JSON objects, plain string labels (`ClientVendor`), integer epoch milliseconds (`TimestampMs`), and string maps (`metadata`) without Rust-specific serialization idioms so external plugins survive any host rewrite between Rust and Clojure or Babashka.
- Out-of-process stdio NDJSON replaces in-process Rust `cdylib` FFI because Rust lacks a stable ABI across compiler versions, `cdylib` excludes non-Rust runtimes, and process boundaries isolate crashes and memory faults without recompiling `agentelegraph`.
- Stdio NDJSON serves as the primary transport rather than Unix domain sockets because parent-child pipes bind process lifetime automatically without socket path cleanup while keeping the JSON-RPC payload transport-independent.
- Every session opens with a mandatory `hello` handshake request carrying `protocol_version` (`1`), `broker_version`, and an opaque JSON `options` object forwarded verbatim from `storage.backends.<alias>.options` so plugins such as a GraalVM `native-image` Datalevin binary receive `{ "db_path": "~/.local/share/agentelegraph/datalevin" }` without per-setting CLI flags.
- The `hello` response declares `protocol_version`, `plugin_name`, `plugin_version`, and a `capabilities` string array advertising optional operations.
- Required v1 operations mirror `BrokerStore` and `/healthz` needs directly:
  - `hello`: validates `protocol_version` and backend `options`, opens or initializes durable state, and returns plugin identity and `capabilities`.
  - `health_check`: verifies backend storage readiness.
  - `health_metrics`: takes `now_ms` and `ttl_seconds` and returns `{ active_sessions, pending_messages }`.
  - `register`: takes `RegisterInput` fields (`session_id`, `vendor`, `workspace`, `description`, `supports_claude_channel`, `caller_already_bound`, `provided_secret`, `generated_secret`, `now_ms`) and returns `{ session, session_secret, created }`.
  - `verify_session_secret`: takes `session_id` and `session_secret` and returns `{ valid }`.
  - `get_session`: takes `session_id` and returns `{ session }` (`SessionRecord` or `null`).
  - `list_sessions`: takes `now_ms` and `ttl_seconds` and returns `{ sessions }` ordered ascending by `session_id` with exact `unread_count`.
  - `send_message`: takes `SendMessageInput` (`from_session`, `to_session`, `thread_id`, `body`, `metadata`, `now_ms`) and returns `{ message }` with a positive monotonic `id`.
  - `drain_unread`: takes `session_id` and `now_ms`, atomically transitions all `pending` messages for `session_id` to `delivered`, updates `last_seen_at`, and returns `{ messages }` in ascending `id` order.
  - `prune_expired`: takes `now_ms` and `ttl_seconds` and returns `{ removed }`.
  - `shutdown`: signals graceful flush and exit before `stdin` closes.
- Optional capability-gated v1 operations allow forward evolution without breaking `protocol_version`:
  - `revoke_message`: advertised via `"revoke_message"` in `hello` `capabilities`, taking `message_id`, `from_session`, and `now_ms` to cancel an undelivered `pending` message and returning `{ revoked }`.
- `src/storage/protocol.rs` defines strongly typed `serde` request, response, capability, and error structs matching `docs/storage-plugin-protocol.md` with round-trip serialization tests.

## Transition

- Author `docs/storage-plugin-protocol.md` specifying the v1 NDJSON JSON-RPC 2.0 framing, transport rationale, `hello` handshake with opaque `options`, capability flags, and full request/response schemas.
- Create `src/storage/protocol.rs` containing typed `serde` DTOs for `hello`, `health_check`, `health_metrics`, `register`, `verify_session_secret`, `get_session`, `list_sessions`, `send_message`, `drain_unread`, `prune_expired`, `revoke_message`, and `shutdown`.
- Wire `pub mod protocol;` into `src/storage/mod.rs` (when `broker-store-boundary` lands) or keep `src/storage/protocol.rs` unit-tested with `serde_json` golden fixture round-trips.
