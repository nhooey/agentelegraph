---
state: proposed
needs:
  - plugin-config-definitions
touches:
  - src/config/
  - src/cli/mod.rs
  - src/cli/config.rs
observed-commit: 61fc760
---

# Layered merge and schema validation

## Observed state

`validate_keys` in `src/config/validate.rs` checks only a flat two-level `KNOWN_KEYS` array and rejects any YAML mapping nested past two levels.
`load_config` in `src/config/` merges only shipped defaults, a single user YAML file, environment variables, and CLI flags, without a system configuration layer or alias validation.

## Desired state

- Configuration layers merge in precedence order: shipped defaults, optional system configuration (`--system-config`, `AGENTELEGRAPH_SYSTEM_CONFIG`, or `/etc/agentelegraph/config.yaml`), sparse user configuration (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`), environment variables, and CLI flags.
- `ConfigSource` includes `System(PathBuf)` and `EffectiveConfig::render_with_provenance` reports per-leaf provenance for every scalar and plugin definition key under `plugins.storage.backends.<alias>` and `plugins.multiplexer.plugins.<alias>`.
- Merging follows deterministic collection rules across all layers: maps (`backends`, `plugins`, `env`, and `options`) merge recursively key by key, while lists (`args` and `plugins.multiplexer.order`) replace whole when overridden.
- `validate_keys` enforces strict schema keys across `plugins.storage`, `plugins.storage.backends.<alias>`, `plugins.storage.backends.sqlite.options`, `plugins.multiplexer`, and `plugins.multiplexer.plugins.<alias>` with Levenshtein typo suggestions while permitting arbitrary alias names under `backends` and `plugins` and arbitrary keys inside `env` and external `options` maps.
- `validate_config` verifies that `plugins.storage.backend` resolves to an entry present in `plugins.storage.backends` and that every alias in `plugins.multiplexer.order` resolves to an entry in `plugins.multiplexer.plugins`, rejecting unknown aliases with an error suggesting the closest defined alias.
- Environment variables (`AGENTELEGRAPH_STORAGE_BACKEND`, `AGENTELEGRAPH_STORAGE_DB_PATH`, `AGENTELEGRAPH_STORAGE_BUSY_TIMEOUT_MS`) and CLI flags (`--storage-backend`, `--system-config`, `--db-path`) continue to work, with `--db-path` updating `plugins.storage.backends.sqlite.options.db_path`.
- Legacy YAML keys (`storage.db_path`, `storage.busy_timeout_ms`, `launch.sync_mux_title`, and `launch.sync_cmux_workspace`) in user configs map onto their canonical `plugins.*` paths while emitting a deprecation warning naming the canonical path.
- Existing config unit tests (`shipped_defaults_parse_and_cover_exact_schema_keys`, `shipped_defaults_document_every_key_with_a_comment`, `empty_user_config_matches_defaults`, unknown-key suggestions, and provenance checks) remain complete and green.

## Transition

- Refactor `validate_keys`, `set_dotted_key`, `record_leaf_sources`, and `collect_rendered_provenance_lines` across `src/config/merge.rs`, `src/config/provenance.rs`, and `src/config/validate.rs` to handle arbitrary plugin aliases, recursive map merging, whole-list replacement for `args` and `order`, and open `env`/`options` maps.
- Add `ConfigSource::System(PathBuf)` and `--system-config` / `AGENTELEGRAPH_SYSTEM_CONFIG` loading in `src/config/` and wire `--system-config` into `src/cli/mod.rs` and `src/cli/config.rs`.
- Add `storage_backend: Option<String>` to `FlagOverrides` and `AGENTELEGRAPH_STORAGE_BACKEND` to `src/config/env.rs`, plus legacy `storage.*` and `launch.sync_*` deprecation mapping.
- Add unit tests in `src/config/tests.rs` covering external storage and multiplexer sparse overrides, list replacement on `args` and `order`, unknown alias suggestions, open `options` preservation (including Datalevin `{ db_path: ... }` and `cmux` `{ sync_workspace: true }`), system-layer provenance, and legacy key warnings.
