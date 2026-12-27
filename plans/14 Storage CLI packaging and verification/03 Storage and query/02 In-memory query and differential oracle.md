---
state: implemented
needs:
  - sqlite-decoder-and-query-hardening
touches:
  - src/core/state.rs
  - src/core/state/tests.rs
  - src/storage/mod.rs
  - src/storage/contract_tests.rs
  - src/broker/service.rs
  - src/broker/query.rs
  - src/broker/send.rs
  - src/protocol/http.rs
  - src/protocol/mcp/mod.rs
  - tests/integration/store_differential/mod.rs
  - tests/integration/store_differential/ops.rs
  - tests/integration/store_differential/oracle.rs
observed-commit: d0c971c
---

# Pure BrokerState query engine, legacy shim retirement, and store differential oracle

## Observed state

`InMemoryStore::query()` and `InMemoryStore::caller_awareness()` return `StorageError::Unsupported` (`src/storage/mod.rs`), forcing `BrokerService::health_metrics`, `send_filtered_message`, and `BrokerWakeProbe` to fall back to `list_sessions` / `list_messages` (which drop active listeners past TTL and exited sessions from `Stale` queries), `ClientVendor::Other("")` poisons SQLite reads while `ClientVendor::Other("codex")` diverges between stores, dead `activity_snapshot` / legacy `list_sessions` / `list_messages` methods remain in `BrokerStore` and `BrokerService`, and `tests/integration/store_differential/` never exercises `query()`, `caller_awareness()`, non-monotonic clock steps, `now = 0`, `ttl_seconds = u64::MAX`, or older-ID `get_message`.

## Desired state

- `BrokerState` (`src/core/state.rs`) implements pure `query(&Query, &StorageQueryContext)` (all four views: `Sessions`, `Messages`, `Threads`, `Summary`) and `caller_awareness(...)`, and `InMemoryStore` delegates directly to them with exact behavioral equivalence to `SqliteStore`.
- Both `InMemoryStore` and `SqliteStore` canonicalize and validate `ClientVendor::parse(input.vendor.as_label())?` on registration so empty or alias vendor strings behave identically across stores.
- Dead `BrokerStore::activity_snapshot`, `BrokerService::{list_sessions, list_messages, activity}`, unused legacy HTTP/MCP DTOs (`src/protocol/http.rs`, `src/protocol/mcp/mod.rs`), and `StorageError::Unsupported` fallback branches (including in `BrokerWakeProbe`) are removed so every broker path uses uniform `query()` and `caller_awareness()`.
- `tests/integration/store_differential/` uses `proptest::proptest!` and `proptest::strategy::Strategy` to fuzz randomized operation sequences including `query()` (all views, selectors, sorts, `include_body`, `since_id`), `caller_awareness()`, non-monotonic clock steps, `now = 0`, `ttl_seconds = u64::MAX`, and older-ID `get_message`, asserting step-by-step parity between `InMemoryStore` and `SqliteStore`.

### Check

- `cargo test --test integration store_differential` runs full `proptest` differential sequences over `query()`, `caller_awareness()`, and edge clocks with zero divergences between `InMemoryStore` and `SqliteStore`.
- `cargo test --workspace` and `src/storage/contract_tests.rs` pass with `ClientVendor` canonicalization verified and zero remaining `StorageError::Unsupported` query fallbacks.

## Transition

1. Canonicalize `ClientVendor::parse` in both `BrokerState::register` and `SqliteStore::register`, and implement pure `BrokerState::query` and `BrokerState::caller_awareness` in `src/core/state.rs` wired into `InMemoryStore` (`src/storage/mod.rs`).
2. Switch `BrokerService::health_metrics`, `send_filtered_message`, `BrokerWakeProbe`, and any remaining callers exclusively onto `query()` / `caller_awareness()`, then delete `BrokerStore::activity_snapshot`, `BrokerService::{list_sessions, list_messages, activity}`, and dead legacy DTOs.
3. Expand `src/storage/contract_tests.rs` and `tests/integration/store_differential/{mod,ops,oracle}.rs` to fuzz `query()`, `caller_awareness()`, non-monotonic clocks, `now = 0`, `ttl_seconds = u64::MAX`, and historical `get_message` lookups.
