---
state: proposed
needs: []
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - src/config/mod.rs
observed-commit: f78fe5c
---

# Backend definitions in YAML config

## Observed state

`config/defaults.yaml` defines only two flat keys under `storage`: `storage.db_path` and `storage.busy_timeout_ms`.
`StorageConfig` in `src/config/mod.rs` models only those two SQLite fields and `config/schema.yaml` exposes no backend selector or external plugin definition map.

## Desired state

- `storage` follows the named-definitions-and-selector pattern: `storage.backend` selects one alias (default `"sqlite"`) from the `storage.backends` map keyed by alias, with no `enabled` boolean inside definitions.
- `config/defaults.yaml` ships the complete `sqlite` default definition under `storage.backends.sqlite` with a descriptive comment above every key:
  - `storage.backend: sqlite`
  - `storage.backends.sqlite.kind: sqlite`
  - `storage.backends.sqlite.options.db_path: "~/.local/share/agentelegraph/broker.sqlite3"`
  - `storage.backends.sqlite.options.busy_timeout_ms: 5000`
- Each entry in `storage.backends.<alias>` deserializes via a tagged `StorageBackendConfig` enum discriminated by `kind`:
  - `kind: sqlite` validates typed SQLite `options` (`db_path`, `busy_timeout_ms >= 1`).
  - `kind: external` accepts non-empty `command`, optional `args` list (default `[]`), optional `env` string map (default `{}`), `timeout_ms` (`>= 1`, default `5000`), `startup` (`eager` or `lazy`, default `eager`), `restart_policy` (`on-failure` or `never`, default `on-failure`), and an opaque `options` JSON/YAML object map (default `{}`) forwarded verbatim in `hello`.
- Sparse user configurations can declare an external plugin such as a GraalVM `native-image` Datalevin backend in a concise block:
  ```yaml
  storage:
    backend: datalevin
    backends:
      datalevin:
        kind: external
        command: agentelegraph-storage-datalevin
        options:
          db_path: "~/.local/share/agentelegraph/datalevin"
  ```
- `config/schema.yaml` is regenerated from `schemars::schema_for!(AppConfig)` so `yaml-language-server` provides live autocomplete, enum checks, and documentation for `storage.backend` and `storage.backends.<alias>`.

## Transition

- Define `StorageConfig`, `StorageBackendConfig` (`Sqlite` and `External` variants), `SqliteBackendOptions`, `StartupMode`, and `RestartPolicy` with `schemars::JsonSchema` derives in `src/config/mod.rs`.
- Update `config/defaults.yaml` with commented `storage.backend` and `storage.backends.sqlite` defaults.
- Regenerate `config/schema.yaml` using `UPDATE_SCHEMA=1 cargo test shipped_schema_yaml_matches_generated_schema`.
