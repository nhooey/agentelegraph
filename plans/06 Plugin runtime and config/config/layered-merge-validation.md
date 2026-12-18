---
state: implemented
needs:
  - plugin-config-definitions
touches:
  - src/cli/config/manage.rs
  - src/cli/mod.rs
  - src/config/
  - tests/config_cli.rs
observed-commit: 9c9f6b6
---

# System config layer and plugin alias validation

## Observed state

`src/config/` already migrated to `cli-plugin-config` (`745b830`), providing recursive YAML merging, `#[serde(deny_unknown_fields)]` schema enforcement, `AGENTELEGRAPH__*` environment overrides, `config show|check|print-default|schema` (`src/cli/config/manage.rs`), and unified `plugins:` model structs in `src/config/model.rs`.
However, `load_config` (`src/config/mod.rs`) merges only shipped defaults, a single user YAML file, environment variables, and CLI flags—with no optional `--system-config` / `AGENTELEGRAPH_SYSTEM_CONFIG` layer for Nix-generated plugin declarations, no `--storage-backend` CLI flag, no alias cross-reference checks in `src/config/validate.rs`, and no deprecation bridge from legacy `storage.*` / `launch.sync_*` keys onto `plugins.*`.

## Desired state

- Configuration layers merge in deterministic precedence order via `cli-plugin-config`: shipped defaults, optional system configuration (`--system-config`, `AGENTELEGRAPH_SYSTEM_CONFIG`, or `/etc/agentelegraph/config.yaml`), sparse user configuration (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`), `AGENTELEGRAPH__*` environment variables, and CLI flags.
- `validate_config` (`src/config/validate.rs`) verifies that `plugins.storage.backend` resolves to an alias present in `plugins.storage.backends` and that every alias in `plugins.multiplexer.order` resolves to an alias present in `plugins.multiplexer.plugins`, failing with a clear diagnostic naming available aliases.
- `FlagOverrides` (`src/config/model.rs`), `src/cli/mod.rs`, and `src/cli/config/manage.rs` accept `--system-config <path>` and `--storage-backend <alias>`, with `--db-path` updating `plugins.storage.backends.sqlite.options.db_path`.
- Legacy user YAML keys (`storage.db_path`, `storage.busy_timeout_ms`, `storage.synchronous`, `launch.sync_mux_title`, `launch.sync_cmux_workspace`) map cleanly onto their canonical `plugins.*` paths while emitting a clear deprecation warning naming the canonical path.

## Transition

- Add optional system-config YAML layering (`--system-config` / `AGENTELEGRAPH_SYSTEM_CONFIG`) and `--storage-backend` to `src/config/mod.rs`, `src/config/model.rs`, `src/cli/mod.rs`, and `src/cli/config/manage.rs`.
- Add plugin alias cross-reference validation (`plugins.storage.backend` and `plugins.multiplexer.order`) in `src/config/validate.rs` and legacy key deprecation bridging.
- Add unit and CLI tests in `src/config/tests.rs` and `tests/config_cli.rs` covering system-config + user sparse overrides, unknown alias rejection, open `env`/`options` map preservation, and legacy key warnings.
