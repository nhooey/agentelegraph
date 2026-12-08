---
state: implemented
needs: []
touches:
  - src/config/
  - src/core/model/
observed-commit: a92ea30
---

# Nested configuration and core domain model

## Observed state

`src/config/mod.rs` (1,755 lines; 4 recent commits) bundles typed config structs, environment variable overrides, YAML layering and merging, per-leaf provenance rendering, `schemars` JSON Schema generation, key/value validation with Levenshtein suggestions, and all config unit tests in one file.
`src/core/model.rs` (1,434 lines) bundles ID newtypes, session records and registration types, message records, delivery states, and `DomainError` definitions in one file.

## Desired state

- `src/config/` is split into focused submodules preserving all public re-exports in `src/config/mod.rs`:
  - `src/config/mod.rs`: top-level `load_config` / `load_from_environment` entrypoints and `pub use` re-exports.
  - `src/config/model.rs`: typed configuration structs (`AppConfig`, `ServerConfig`, `StorageConfig`, `LaunchConfig`, `DisplayConfig`, `FlagOverrides`, `EffectiveConfig`, `ConfigSource`).
  - `src/config/env.rs`: environment variable extraction and typed parsing.
  - `src/config/merge.rs`: layered YAML merge and dotted-key override application.
  - `src/config/provenance.rs`: per-leaf provenance tracking and annotated YAML rendering.
  - `src/config/schema.rs`: `schemars` JSON Schema generation helpers.
  - `src/config/validate.rs`: known-key validation, Levenshtein typo suggestions, and value invariants.
  - `src/config/tests.rs`: config unit tests (including defaults, comments, schema parity, merge, and provenance tests).
- `src/core/model.rs` is split into a nested directory module preserving all public re-exports in `src/core/model/mod.rs`:
  - `src/core/model/mod.rs`: `DomainError`, shared traits/helpers, and `pub use` re-exports.
  - `src/core/model/ids.rs`: validated ID and timestamp newtypes (`SessionId`, `SessionSecret`, `MessageId`, `TimestampMs`).
  - `src/core/model/session.rs`: `ClientVendor`, `SessionMode`, `SessionRecord`, `SessionSummary`, `RegisterInput`, `RegisterOutput`.
  - `src/core/model/message.rs`: `MessageRecord`, `SendMessageInput`, and metadata normalization helpers.
  - `src/core/model/delivery.rs`: `DeliveryState` and delivery transition helpers.
- All existing imports (`crate::config::*`, `crate::core::model::*`, `crate::core::*`) continue to compile without caller changes.

## Transition

- Split `src/config/mod.rs` into `src/config/{mod.rs, model.rs, env.rs, merge.rs, provenance.rs, schema.rs, validate.rs, tests.rs}` preserving every public symbol via `pub use` in `src/config/mod.rs`.
- Split `src/core/model.rs` into `src/core/model/{mod.rs, ids.rs, session.rs, message.rs, delivery.rs}` preserving every public symbol via `pub use` in `src/core/model/mod.rs` and `src/core/mod.rs`.
- Verify `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check` pass cleanly.
