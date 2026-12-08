---
state: implemented
needs:
  - unicode-width-and-ansi-consolidation
touches:
  - src/core/display.rs
  - src/broker/mod.rs
  - src/cli/hook.rs
observed-commit: 3f9764e
---

# Remove hardcoded display defaults and decompose display module

## Observed state

`impl Default for DisplayFormat` in `src/core/display.rs:237-257` hardcodes display default values in Rust code, duplicating `config/defaults.yaml:30-60` and violating the `design-hygiene` shipped-defaults invariant (the sole high-severity finding from the repository skill audit).
Production call sites at `src/broker/mod.rs:158` and `src/cli/hook.rs:61` rely on `DisplayFormat::default()` instead of threading `DisplayFormat` explicitly from `EffectiveConfig` or shipped `config/defaults.yaml`.
`src/core/display.rs` is 2,484 lines long, contains three `#[allow(clippy::too_many_arguments)]` functions (`src/core/display.rs:834`, `src/core/display.rs:861`, and `src/core/display.rs:979`), and uses imperative `let mut` / `.push()` builder loops (`src/core/display.rs:472-489`, `505-525`, `596-609`, `891-913`, and `1026-1045`).

## Desired state

- `impl Default for DisplayFormat` is removed from production code so `config/defaults.yaml` is the single source of truth for shipped display defaults.
- Production call sites in `src/broker/mod.rs` and `src/cli/hook.rs` construct `DisplayFormat` explicitly from `EffectiveConfig` (or from `load_shipped_defaults()` where no user config layer applies), and test helpers construct test fixtures explicitly without reintroducing a production `Default` impl.
- `src/core/display.rs` is decomposed into focused submodules under `src/core/display/` (such as `mod.rs`, `format.rs`, `wrap.rs`, `card.rs`, and `table.rs`) with clear deep-module boundaries and re-exports preserving the public API of `crate::core::display`.
- All three `#[allow(clippy::too_many_arguments)]` suppressions (`display.rs:834, 861, 979`) are eliminated by grouping related arguments into typed request or context structs.
- The imperative `let mut` / `.push()` builders (`display.rs:472-489, 505-525, 596-609, 891-913, 1026-1045`) are rewritten as clear functional iterator expressions in accordance with `rust-hygiene-functional-style`.

## Transition

- Remove `impl Default for DisplayFormat` in `src/core/display.rs:237-257` and update `src/broker/mod.rs:158`, `src/cli/hook.rs:61`, and test call sites to thread `DisplayFormat` explicitly from `EffectiveConfig` or shipped `defaults.yaml`.
- Split `src/core/display.rs` into focused submodules under `src/core/display/` (`mod.rs`, `format.rs`, `wrap.rs`, `card.rs`, `table.rs`), keeping public re-exports intact.
- Introduce typed context/request structs for the three multi-argument rendering helpers (`display.rs:834, 861, 979`) and delete their `#[allow(clippy::too_many_arguments)]` attributes.
- Refactor the imperative `let mut` / `.push()` collection builders (`display.rs:472-489, 505-525, 596-609, 891-913, 1026-1045`) into functional iterator pipelines (`map`, `flat_map`, `chain`, `collect`).
- Run `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check`.
