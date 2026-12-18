---
state: proposed
needs:
  - external-storage-store
  - broker-backend-selection
touches:
  - src/storage/conformance.rs
  - src/storage/mod.rs
  - src/plugins/conformance.rs
  - src/cli/config/plugin.rs
  - tests/plugin_conformance.rs
observed-commit: 9c9f6b6
---

# Storage black-box conformance, differential suite, and verify CLI

## Observed state

Persistence tests are split between unit tests inside `src/core/state.rs` (testing `BrokerState` including one `proptest` FIFO check) and SQLite-specific tests inside `src/storage/sqlite/tests.rs`.
No backend-agnostic storage conformance harness runs identical black-box contract, concurrency, crash-recovery, and differential `proptest` suites across `InMemoryStore`, `SqliteStore`, and external storage plugins, and `agentelegraph plugin verify` does not yet run storage-domain checks.

## Desired state

- `src/storage/conformance.rs` exposes a reusable, deterministic black-box storage conformance suite over the host-agnostic stdio JSON-RPC 2.0 wire contract and the async `StorageBackend` boundary (building on Plan `12`'s `src/storage/contract_tests.rs` when landed):
  - `health_check` readiness and `health_metrics` parity with active session and pending message counts.
  - `register` creation vs metadata refresh, `mode` persistence, `mark_session_exited` transitions, preservation of `registered_at` and `session_secret`, `EmptyWorkspace` rejection, blank `description` normalization, `UnauthorizedSession` rejection on hijack attempts, `get_session` lookup accuracy, and `verify_session_secret` true/false checks.
  - `send_message` validation (`EmptyMessageBody`, `UnknownTargetSession`), positive monotonic `MessageId` assignment, `metadata` map round-tripping, blank `thread_id` normalization, `unread_alert_at` persistence, and any landed Plan `12` idempotency and ack-lease semantics.
  - Atomic FIFO `drain_unread` and selective `drain_matching_reply` marking messages `delivered` with `delivered_at`, advancing `last_seen_at`, and guaranteeing zero duplicate deliveries across immediate re-drains and concurrent `send_message`/`drain_unread` tasks.
  - `query` (sessions, messages, threads, summary views) non-destructive peek invariants, TTL boundary filtering, and `caller_awareness` pending outbound/inbound accuracy.
  - `revoke_message` and atomic one-shot `claim_due_unread_alerts` semantics under concurrent ticks.
  - `prune_expired` removal of stale sessions and orphaned messages while preserving active sessions, plus `mcp_sessions` save/load/bind/delete round-trips.
  - Persistence and crash recovery across process restart (when configured with a persistent directory) verifying registered sessions, secrets, `mcp_sessions`, pending messages, and alert deadlines survive both graceful `shutdown` and abrupt `SIGKILL` followed by a fresh plugin instance.
  - A `proptest` differential test reusing and extending the stateful harness introduced in [03 Deterministic guardrails](../../03%20Deterministic%20guardrails/testing/proptest-differential-and-chunk-fuzz.md) to drive randomized sequences of `register`, `send_message`, `drain_unread`, `revoke_message`, `query`, `caller_awareness`, `claim_due_unread_alerts`, `get_session`, `verify_session_secret`, and `prune_expired` against any `StorageBackend` and assert step-by-step state equivalence with the pure `BrokerState` reference model.
- `agentelegraph plugin verify` (`src/cli/config/plugin.rs` and `src/plugins/conformance.rs`) supports `--domain storage` (and `--domain auto` detection of `capabilities.storage`) plus `--persistent-dir <PATH>` / `{db_dir}` placeholder substitution so external storage repositories (such as a GraalVM `native-image` Datalevin plugin flake) run `agentelegraph plugin verify` directly in `nix flake check` with zero network access and isolated temporary directories.
- `tests/plugin_conformance.rs` runs the full storage suite in `cargo test` against `InMemoryStore`, `SqliteStore`, and a reference subprocess storage plugin.

## Transition

- Create `src/storage/conformance.rs` implementing all storage contract checks, concurrency stress tests, persistent reopen/SIGKILL recovery checks, and the differential `BrokerState` `proptest` harness, exporting `pub mod conformance;` from `src/storage/mod.rs`.
- Wire storage-domain verification and `--persistent-dir` / `{db_dir}` handling into `src/plugins/conformance.rs` and `src/cli/config/plugin.rs`.
- Extend `tests/plugin_conformance.rs` to execute the identical storage conformance suite against `InMemoryStore`, `SqliteStore`, and a reference external storage plugin fixture.
