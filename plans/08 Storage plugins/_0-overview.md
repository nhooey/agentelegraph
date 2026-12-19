---
state: proposed
needs:
  - 06 Plugin runtime and config/goal
  - 04 Uniform query and outbound status/goal
  - 05 Unread timeout alerts/goal
  - storage-capability-contract
  - broker-store-boundary
  - external-storage-store
  - broker-backend-selection
  - storage-conformance-and-verify
  - nix-module-and-plugin-guide
observed-commit: 9c9f6b6
---

# Storage plugins

## Observed state

Persistence in `agentelegraph` is limited to the in-process `SqliteStore` (`src/storage/sqlite/`) and test-only `InMemoryStore` (`src/storage/mod.rs`), while `StorageError` embeds `rusqlite::Error` directly and `BrokerStore` methods are synchronous under a `tokio::sync::Mutex` in `BrokerService` (`src/broker/`).
`BrokerStore` already includes `mark_session_exited`, `drain_matching_reply`, `revoke_message`, `mcp_sessions` persistence (`load_mcp_session`, `save_mcp_session`, `bind_mcp_session`, `delete_mcp_session`), and multi-bot reliability/observability operations (idempotent sends, message history, acknowledgments, ack leases, and `activity_snapshot`), while upstream plans add `query`, `caller_awareness`, and `claim_due_unread_alerts`, yet no `storage/*` JSON-RPC wire contract, async `StorageBackend` boundary, supervised `ExternalPluginStore`, or black-box storage conformance suite exists.

## Non-goals

- General stdio JSON-RPC 2.0 framing, `SupervisedPluginClient`, unified `plugins:` YAML config parsing, and base Nix module scaffolding belong to [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md).
- Multiplexer plugins and `cmux`/`tmux` extraction belong to [Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md).
- Multi-broker shared clustering or distributed `WakeupHub` synchronization across multiple `agentelegraph serve` processes remains out of scope because wakeups and `PushChannelRegistry` streams live in-process in `BrokerService`.
- Embedding external database engines or non-Rust runtimes (JVM, GraalVM, Go, or SWI-Prolog) into the Rust `agentelegraph` binary or its `Cargo.toml` is out of scope; external storage backends run out of process over stdio NDJSON.

## Rabbit holes

> [!WARNING]
> Do not design the `storage/*` RPC contract against legacy pre-query `list_sessions` methods; define the v1 wire schema once against the final `BrokerStore` surface (`mcp_sessions`, uniform `query` + `caller_awareness`, `revoke_message`, and `claim_due_unread_alerts`).

- Do not allow blocking `SqliteStore` or stdio child-process I/O to run directly on Tokio reactor worker threads inside `BrokerService`.
- Do not couple `StorageError` or `storage/*` wire payloads to `rusqlite::Error` or Rust-specific serialization idioms.
- Do not skip crash-recovery and `proptest` differential verification against `BrokerState`; external storage engines must match built-in SQLite semantics under concurrent sends, drains, revokes, queries, alert claims, and abrupt restarts.

## Architecture and domain split

This plan converges on the outputs of [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md), and [Unread timeout alerts](../05%20Unread%20timeout%20alerts/_0-overview.md) so the external storage RPC wire contract and conformance suite are defined once against the final `BrokerStore` surface:

- **Protocol:** v1 `storage/*` JSON-RPC 2.0 wire contract covering `health_metrics`, `register` (with `mode` and any optional Plan `10` session metadata), `mark_session_exited`, `verify_session_secret`, `get_session`, `query`, `caller_awareness`, `send_message` (with `unread_alert_at` plus idempotency and ack-lease fields), `drain_unread`, `drain_matching_reply`, `revoke_message`, `claim_due_unread_alerts`, `prune_expired`, `mcp_sessions` persistence, and multi-bot operations (`list_messages`, `ack_message`, `get_message`, ack leases, `activity_snapshot`).
- **Runtime:** backend-agnostic `StorageError` and async `StorageBackend` boundary keeping built-in SQLite at zero IPC via `spawn_blocking`, plus `ExternalPluginStore` adapting `SupervisedPluginClient` to `StorageBackend`.
- **Broker:** active backend resolution in `run_server` (`plugins.storage.backend`), `/healthz` `503` degraded reporting, `--storage-backend` CLI wiring, graceful child shutdown, and end-to-end Streamable HTTP MCP testing with a subprocess storage plugin.
- **Conformance:** reusable black-box storage contract, concurrency, restart/SIGKILL durability, and `proptest` differential suite (`src/storage/conformance.rs`, building on `src/storage/contract_tests.rs` and `tests/integration/store_differential/`), plus `--domain storage` and `--persistent-dir` support in `agentelegraph plugin verify`.
- **Packaging:** `services.agentelegraph.plugins.storage.*` Nix module wiring (`lib.getExe`), Datalevin GraalVM `native-image` walkthrough, storage backend landscape matrix, language-agnostic plugin skeleton checklist, and `docs/host-architecture.md`.

```mermaid
flowchart LR
  runtime["Plugin runtime and config"]
  query["Uniform query and outbound status"]
  alerts["Unread timeout alerts"]
  contract["Protocol (storage/* contract)"]
  boundary["Runtime (async StorageBackend and SQLite)"]
  external["Runtime (ExternalPluginStore)"]
  broker["Broker (backend selection and lifecycle)"]
  conformance["Conformance (storage suite and verify CLI)"]
  packaging["Packaging (Nix module and plugin guide)"]

  runtime --> contract
  query --> contract
  alerts --> contract
  contract --> boundary
  boundary --> external
  boundary --> broker
  external --> broker
  external --> conformance
  broker --> conformance
  conformance --> packaging
```

## Desired state

- `agentelegraph` ships built-in `sqlite` as its zero-IPC default behind an async backend-agnostic `StorageBackend` boundary while running external storage plugins (such as GraalVM `native-image` Datalevin, Datahike, CozoDB, Dolt, or XTDB) out of process with opaque `options` delivery, bounded timeouts, and crash supervision.
- The v1 `storage/*` JSON-RPC 2.0 wire contract covers the complete `BrokerStore` surface (`mcp_sessions`, uniform `query` + `caller_awareness`, `revoke_message`, `claim_due_unread_alerts`, and `health_metrics`) once without legacy shims.
- `agentelegraph plugin verify --domain storage` validates standalone external storage plugin binaries end to end including `proptest` differential equivalence against `BrokerState` and persistence across graceful shutdown and `SIGKILL` restart.
- `services.agentelegraph.plugins.storage` in Darwin and Home Manager Nix modules wires external storage plugin flake packages declaratively via `lib.getExe`, and `README.md`, `docs/plugin-protocol.md`, and `docs/host-architecture.md` document backend trade-offs, host portability, and external plugin authoring.

### Check

- `cargo test` passes the storage conformance and differential `proptest` suite against `InMemoryStore`, `SqliteStore`, and a reference external storage plugin fixture, plus end-to-end Streamable HTTP MCP tests in `tests/e2e_broker/`.
- `agentelegraph plugin verify --domain storage` verifies standalone external storage plugin binaries including persistence across restart.
- `docs/plugin-protocol.md`, `docs/host-architecture.md`, and `README.md` document the `storage/*` protocol, Datalevin walkthrough, storage backend trade-off matrix, and Rust-versus-Clojure/Babashka dual-path guidance.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Darwin/Home Manager storage module evaluation checks.
