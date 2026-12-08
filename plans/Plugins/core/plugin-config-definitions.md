---
state: proposed
needs:
  - wire-contract
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - src/config/mod.rs
observed-commit: a92ea30
---

# Unified plugin definitions in YAML config

## Observed state

`config/defaults.yaml` defines only flat storage keys (`storage.db_path`, `storage.busy_timeout_ms`) and flat multiplexer keys (`launch.sync_mux_title`, `launch.sync_cmux_workspace`).
`src/config/mod.rs` models no general plugin definition map, and `config/schema.yaml` exposes no `plugins:` section for selecting storage backends or ordering multiplexer plugins.

## Desired state

- All plugin domains share a unified top-level `plugins:` configuration section using named definitions and explicit selectors (with no `enabled` boolean inside definitions):
  - **`plugins.storage`:** selects one active alias via `plugins.storage.backend` (default `"sqlite"`) from `plugins.storage.backends.<alias>`.
  - **`plugins.multiplexer`:** configures `plugins.multiplexer.order` (ordered priority list of aliases tried during `detect`, default `["cmux", "tmux"]`), `plugins.multiplexer.fallback` (`"osc2"` or `"none"`, default `"osc2"`), `plugins.multiplexer.sync_title` (`bool`, default `true`), and `plugins.multiplexer.plugins.<alias>` map of named multiplexer plugins.
- External plugin entries across both domains share one `ExternalPluginConfig` schema: non-empty `command`, optional `args` list (default `[]`), optional `env` string map (default `{}`), `timeout_ms` (`>= 1`, default `5000` for storage and `1000` for one-shot multiplexer calls), `startup` (`eager` or `lazy`, default `eager` for storage), `restart_policy` (`on-failure` or `never`, default `on-failure`), and an opaque `options` JSON/YAML object map (default `{}`) forwarded verbatim in `initialize`.
- `config/defaults.yaml` ships complete commented defaults for both domains:
  - `plugins.storage.backend: sqlite`
  - `plugins.storage.backends.sqlite.kind: sqlite`
  - `plugins.storage.backends.sqlite.options.db_path: "~/.local/share/agentelegraph/broker.sqlite3"`
  - `plugins.storage.backends.sqlite.options.busy_timeout_ms: 5000`
  - `plugins.multiplexer.sync_title: true`
  - `plugins.multiplexer.fallback: osc2`
  - `plugins.multiplexer.order: [cmux, tmux]`
  - `plugins.multiplexer.plugins.cmux` and `plugins.multiplexer.plugins.tmux` pointing to the bundled multiplexer plugin commands with commented default `options` (including `sync_workspace: false` on `cmux`).
- Sparse user configurations can declare an external storage plugin (such as a GraalVM `native-image` Datalevin backend) or a custom multiplexer plugin concisely:
  ```yaml
  plugins:
    storage:
      backend: datalevin
      backends:
        datalevin:
          kind: external
          command: agentelegraph-storage-datalevin
          options:
            db_path: "~/.local/share/agentelegraph/datalevin"
    multiplexer:
      order: [zellij, cmux, tmux]
      plugins:
        zellij:
          kind: external
          command: agentelegraph-mux-zellij
          options: {}
  ```
- `config/schema.yaml` is regenerated from `schemars::schema_for!(AppConfig)` so `yaml-language-server` provides live autocomplete, enum checks, and documentation for `plugins.storage` and `plugins.multiplexer`.

## Transition

- Define `PluginsConfig`, `StoragePluginDomainConfig`, `StorageBackendConfig` (`Sqlite` and `External` variants), `SqliteBackendOptions`, `MultiplexerPluginDomainConfig`, `MultiplexerFallback`, `ExternalPluginConfig`, `StartupMode`, and `RestartPolicy` with `schemars::JsonSchema` derives in `src/config/mod.rs`.
- Update `config/defaults.yaml` with commented `plugins.storage` and `plugins.multiplexer` defaults.
- Regenerate `config/schema.yaml` using `UPDATE_SCHEMA=1 cargo test shipped_schema_yaml_matches_generated_schema`.
