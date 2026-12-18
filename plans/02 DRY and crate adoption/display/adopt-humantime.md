---
state: implemented
needs:
  - chrono-utc-timestamps
touches:
  - Cargo.toml
  - Cargo.lock
  - src/core/display/format.rs
  - src/core/display/mod.rs
  - src/core/display/tests.rs
  - src/bin/mux_e2e/cli.rs
---

# Adopt humantime for duration parsing and formatting

## Observed state

Human-readable duration parsing and formatting are hand-rolled in two places:

- `src/bin/mux_e2e/cli.rs::parse_checkpoints` manually parses single-unit `s`, `m`, and `h` suffixes with custom byte-indexing and overflow checks, rejecting standard compound durations such as `1m30s` or `500ms`.
- `src/core/display/format.rs::format_humantime_ms` hand-rolls millisecond, tenth-of-second, and minute/second rounding math without hour/day support.

## Desired state

- `Cargo.toml` declares `humantime` as a direct dependency.
- `src/bin/mux_e2e/cli.rs::parse_checkpoints` parses each comma-separated checkpoint entry with `humantime::parse_duration`, accepting standard durations (`10s`, `1m`, `1m30s`, `500ms`, `2h`) while enforcing `> Duration::ZERO`, strictly increasing order, and rejecting empty, negative, or unitless entries.
- `src/core/display/format.rs::format_humantime_ms` delegates to `humantime::format_duration`, rounding sub-second durations to whole milliseconds (`< 1s`, e.g. `420ms`) and durations `>= 1s` to whole seconds (`4s`, `1m`, `1m 12s`, `1h 2m`) for clean, consistent compact display.

## Transition

- Add `humantime` to `[dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Replace the manual suffix parser in `src/bin/mux_e2e/cli.rs::parse_checkpoints` with `humantime::parse_duration` while preserving strict positivity, strictly increasing ordering, and empty-entry validation; extend `parse_checkpoints` unit tests to cover compound durations such as `1m30s`.
- Replace the manual rounding/formatting math in `src/core/display/format.rs::format_humantime_ms` with `humantime::format_duration` on millisecond- or second-rounded `std::time::Duration` values, and update `src/core/display/tests.rs` expectations for whole-second `>= 1s` formatting.
- Run `cargo test` and verify display formatting, `e2e_broker`, and `mux_e2e` CLI tests pass.
