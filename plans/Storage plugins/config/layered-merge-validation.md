---
state: proposed
needs:
  - backend-definitions
touches:
  - src/config/mod.rs
observed-commit: f78fe5c
---

# Layered merge and schema validation

## Observed state

`validate_keys` in `src/config/mod.rs` checks only a flat two-level `KNOWN_KEYS` array and rejects any YAML mapping nested past two levels.
`load_config` merges only shipped defaults, a single user YAML file, environment variables, and CLI flags, without a system configuration layer or alias validation.

## Desired state

- Configuration layers merge in precedence order: shipped defaults, optional system configuration (`--system-config`, `AGENTELEGRAPH_SYSTEM_CONFIG`, or `/etc/agentelegraph/config.yaml`), sparse user configuration (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`), environment variables, and CLI flags.
- `ConfigSource` includes `System(PathBuf)` and `EffectiveConfig::render_with_provenance` reports per-leaf provenance for every scalar and backend definition key under `storage.backends.<alias>`.
- Merging follows deterministic collection rules across all layers: maps (`storage.backends`, `storage.backends.<alias>`, `env`, and `options`) merge recursively key by key, while lists (`args`) replace whole when overridden.
- `validate_keys` enforces strict schema keys across `storage`, `storage.backends.<alias>`, and `storage.backends.sqlite.options` with Levenshtein typo suggestions while permitting arbitrary backend alias names under `storage.backends` and arbitrary keys inside `env` and external `options` maps.
- `validate_config` verifies that `storage.backend` resolves to an entry present in `storage.backends`, rejecting unknown aliases with an error suggesting the closest defined alias.
- Environment variables (`AGENTELEGRAPH_STORAGE_BACKEND`, `AGENTELEGRAPH_STORAGE_DB_PATH`, `AGENTELEGRAPH_STORAGE_BUSY_TIMEOUT_MS`) and CLI flags (`--storage-backend`, `--db-path`) continue to work, with `--db-path` updating `storage.backends.sqlite.options.db_path`.
- Legacy YAML keys `storage.db_path` and `storage.busy_timeout_ms` in user configs map onto `storage.backends.sqlite.options.*` while emitting a deprecation warning naming the canonical path.
- Existing config unit tests (`shipped_defaults_parse_and_cover_exact_schema_keys`, `shipped_defaults_document_every_key_with_a_comment`, `empty_user_config_matches_defaults`, unknown-key suggestions, and provenance checks) remain complete and green.

## Transition

- Refactor `validate_keys`, `set_dotted_key`, `record_leaf_sources`, and `collect_rendered_provenance_lines` in `src/config/mod.rs` to handle arbitrary aliases under `storage.backends`, recursive map merging, whole-list replacement for `args`, and open `env`/`options` maps.
- Add `ConfigSource::System(PathBuf)` and `--system-config` / `AGENTELEGRAPH_SYSTEM_CONFIG` loading in `load_config` and `load_from_environment`.
- Add `storage_backend: Option<String>` to `FlagOverrides` and `AGENTELEGRAPH_STORAGE_BACKEND` to `collect_env_overrides`, plus legacy `storage.db_path` / `storage.busy_timeout_ms` deprecation mapping.
- Add unit tests covering external backend sparse overrides, list replacement on `args`, unknown alias suggestions, open `options` preservation (including Datalevin `{ db_path: ... }`), system-layer provenance, and legacy key warnings.
