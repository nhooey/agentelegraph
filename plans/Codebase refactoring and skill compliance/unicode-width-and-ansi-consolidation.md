---
state: implemented
needs: []
touches:
  - Cargo.toml
  - Cargo.lock
  - src/core/display.rs
  - src/launch/exit_banner.rs
  - src/bin/check_agy_workarounds.rs
observed-commit: 3f9764e
---

# Unicode width adoption and ANSI parser consolidation

## Observed state

In `src/core/display.rs:378-380` and `src/core/display.rs:450-459`, visible column width calculation uses a heuristic (`if ch as u32 >= 0x1F300 { 2 } else { 1 }`) combined with three hardcoded zero-width codepoints.
That heuristic miscalculates terminal width for CJK wide characters, combining diacritics, and BMP emoji such as `✅`, `⚠️`, `⏳`, and `✨`, causing misaligned terminal card borders.
Three separate hand-rolled ANSI escape strippers exist across the codebase: `src/core/display.rs:427-729`, `src/launch/exit_banner.rs:11-85`, and `src/bin/check_agy_workarounds.rs:220-262`.
`anstyle-parse` is already present in `Cargo.lock` as a transitive dependency.

## Desired state

- `unicode-width` (`0.2.3`, from `unicode-rs`, zero dependencies, `#![no_std]`, zero `unsafe`) is added to `Cargo.toml` and replaces the ad-hoc width heuristic and hardcoded zero-width list in `src/core/display.rs`, fixing alignment for CJK wide characters, combining diacritics, and BMP emoji (`✅`, `⚠️`, `⏳`, `✨`).
- Plain ANSI stripping across `src/core/display.rs`, `src/launch/exit_banner.rs`, and `src/bin/check_agy_workarounds.rs` is consolidated onto one shared parser (either direct `anstyle-parse` or a promoted shared `AnsiStripper` module), while keeping the tailored SGR-preserving terminal card wrapper in `src/core/display.rs`.
- Deliberate "Keep hand-rolled" library audit verdicts are documented in code comments or module docs so future audits do not re-litigate settled choices:
  - `src/core/filter.rs`: tiny glob matcher.
  - `src/core/display.rs`: UTC timestamp and humantime formatting.
  - `src/core/model.rs`: constant-time secret comparison.
  - `src/config/mod.rs`: YAML layering and Levenshtein unknown-key suggestions.
  - `src/util/mod.rs`: POSIX shell quoting.
  - `src/storage/sqlite.rs`: raw SQLite `schema_migrations` rather than `rusqlite_migration`.
  - `Cargo.toml` / `src/config/mod.rs`: track `serde_yaml_ng` vs. `serde-saphyr` as a future watch item without switching yet.

## Transition

- Add `unicode-width = "0.2.3"` to `Cargo.toml` and replace the hand-rolled character-width helper in `src/core/display.rs:378-380, 450-459` with `unicode_width::UnicodeWidthChar::width`.
- Add unit tests in `src/core/display.rs` covering CJK wide characters, combining diacritics, and BMP emoji (`✅`, `⚠️`, `⏳`, `✨`) to verify exact terminal box border alignment.
- Consolidate the three plain ANSI strippers in `src/core/display.rs:427-729`, `src/launch/exit_banner.rs:11-85`, and `src/bin/check_agy_workarounds.rs:220-262` onto a single shared parser (using `anstyle-parse` or a shared `src/util/ansi.rs` module) while preserving SGR tracking for wrapped terminal cards.
- Record the "Keep hand-rolled" library audit verdicts in concise module documentation comments in the relevant modules (including the `serde_yaml_ng` vs. `serde-saphyr` tracking note).
- Run `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check`.
