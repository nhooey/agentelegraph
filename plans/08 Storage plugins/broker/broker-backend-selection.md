---
state: proposed
needs:
  - broker-store-boundary
  - external-storage-store
touches:
  - src/cli/mod.rs
  - src/cli/daemon/serve.rs
  - src/cli/config/manage.rs
  - src/server/http.rs
  - src/broker/
  - tests/e2e_broker/
observed-commit: 9c9f6b6
---

# Broker storage backend instantiation and lifecycle

## Observed state

`run_server` in `src/cli/daemon/serve.rs` hardcodes `SqliteStore::open(&db_path, config.storage.busy_timeout_ms, config.storage.synchronous)` and ignores any backend selection.
`agentelegraph serve` logs `db_path` assuming SQLite and has no post-server shutdown hook to cleanly terminate an external storage plugin child process.

## Desired state

- `run_server` resolves the active alias `config.plugins.storage.backend` from `config.plugins.storage.backends` and instantiates either the built-in `SqliteStore` (`kind: sqlite`, expanding `~/` in `db_path`) or `ExternalPluginStore` (`kind: external`).
- Startup `tracing::info!` logs the active storage backend alias and kind (`sqlite` or `external` command) without logging sensitive environment values or secrets.
- `agentelegraph status`, `/healthz`, and `agentelegraph serve` support both built-in `sqlite` and external plugin backends identically, reporting `503 Service Unavailable` with `status: "degraded"` when an external plugin is unavailable or timed out.
- After `serve(...)` returns on `SIGINT` or `SIGTERM`, `run_server` explicitly invokes storage shutdown so external storage child processes flush and exit cleanly before `agentelegraph` terminates.
- CLI parsing accepts `--storage-backend <alias>` on `serve`, `config show`, and other config-reading subcommands alongside `--system-config <path>`.

## Transition

- Add a backend factory helper constructing the active `StorageBackend` from `&EffectiveConfig` (and optional `HOME` directory) in `src/storage/mod.rs` or `src/cli/daemon/serve.rs`.
- Update `ServeOverrides` (`src/cli/mod.rs`), `src/cli/config/manage.rs`, and `run_server` (`src/cli/daemon/serve.rs`) to wire `--storage-backend`, construct the configured backend, pass it to `BrokerService`, and await graceful storage shutdown after `serve(...)` finishes.
- Update `/healthz` handler in `src/server/http.rs` and `BrokerService` in `src/broker/` to use `health_metrics` through the async storage boundary cleanly.
- Extend `tests/e2e_broker/` with an end-to-end Streamable HTTP MCP test running `agentelegraph` backed by a test external storage plugin subprocess and verifying graceful shutdown terminates the child.
