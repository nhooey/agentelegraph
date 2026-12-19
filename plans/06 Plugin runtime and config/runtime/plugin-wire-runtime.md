---
state: proposed
needs: []
touches:
  - docs/plugin-protocol.md
  - src/lib.rs
  - src/plugins/mod.rs
  - src/plugins/protocol.rs
  - src/plugins/runtime.rs
  - tests/plugin_runtime.rs
observed-commit: 9c9f6b6
---

# General plugin wire protocol and supervision runtime

## Observed state

`docs/plugin-protocol.md` documents the versioned stdio JSON-RPC 2.0 / NDJSON wire contract, and `config/defaults.yaml` / `src/config/model.rs` already define `plugins.storage` and `plugins.multiplexer`.
An earlier standalone `src/plugins/` implementation was removed in commit `68c2bc3` because no multiplexer or storage plugin consumer existed yet, leaving `src/plugins/` absent until [Multiplexer plugins](../../07%20Multiplexer%20plugins/_0-overview.md) or [Storage plugins](../../08%20Storage%20plugins/_0-overview.md) consumes it.

## Desired state

- `src/plugins/protocol.rs` (exported from `src/plugins/mod.rs` and `src/lib.rs`) implements the host-language-agnostic v1 NDJSON JSON-RPC 2.0 envelope, `initialize` handshake (`protocol_version`, `host_version`, `mode`, opaque `options`, typed `capabilities`), `health_check`, `shutdown`, and structured `error.data` taxonomy (`domain`, `storage`, `multiplexer`, `plugin` with bijective `DomainError` mapping) matching `docs/plugin-protocol.md`.
- `src/plugins/runtime.rs` provides two execution clients over the same wire contract:
  - **`SupervisedPluginClient` (long-lived):** supports `startup: eager | lazy`, inherited environment overlaid with configured `env`, `kill_on_drop(true)`, non-blocking `stderr` forwarding to `tracing` under `agentelegraph::plugin`, per-request `timeout_ms` budgets, corrupt-`stdout` recycling, bounded exponential-backoff restarts under `restart_policy: on-failure`, and graceful `shutdown` -> `SIGTERM` -> `SIGKILL` cleanup.
  - **`OneShotPluginClient` (short-lived):** spawns, runs `initialize` (`mode: "one-shot"`) + target RPCs, closes `stdin`, enforces tight `timeout_ms` budgets, and guarantees child exit for fast CLI and hook paths.
- `tests/plugin_runtime.rs` (or unit/integration tests alongside `src/plugins/`) verifies golden JSON-RPC round-trips, `DomainError` bijection, `options` delivery, timeout handling, `stderr` forwarding, corrupt-`stdout` recycling, crash restart recovery, `SIGTERM` shutdown, and one-shot execution using mock plugin fixtures.

## Transition

- Introduce `src/plugins/mod.rs`, `src/plugins/protocol.rs`, and `src/plugins/runtime.rs` directly alongside the first consuming plugin domain (Plan `07` or Plan `08`) so zero dead code sits unreferenced on `master`.
- Align `docs/plugin-protocol.md` with all current `DomainError` variants (including idempotency, ack, and policy errors) and export `pub mod plugins;` from `src/lib.rs`.
- Add golden wire-protocol and mock-plugin supervision/one-shot tests and verify `cargo test --workspace` and `nix flake check` pass cleanly.
