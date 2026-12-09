---
state: proposed
needs: []
touches:
  - Cargo.toml
  - src/core/display/format.rs
  - src/bin/mux_e2e/cli.rs
observed-commit: 61fc760
---

# Promote chrono for UTC timestamps

## Observed state

Howard Hinnant's civil-from-days UTC calendar algorithm is hand-rolled twice in the repository:

- `src/core/display/format.rs` implements `format_utc_timestamp(ts: TimestampMs) -> String` (`YYYY-MM-DD HH:MM:SS UTC`) using manual Euclidean division and era/day-of-era arithmetic.
- `src/bin/mux_e2e/cli.rs` implements a second copy in `unix_secs_to_utc_ymd_hms(secs: u64)` to build default `run-YYYYMMDD-HHMMSS-pid<pid>` identifiers in `generate_default_run_id`.

Meanwhile, `chrono` is already resolved and compiled in `Cargo.lock` as a transitive dependency of `rmcp`.

## Desired state

- `Cargo.toml` declares `chrono = { version = "0.4", default-features = false, features = ["clock", "std"] }` as a direct dependency without adding any new crates to `Cargo.lock`.
- `src/core/display/format.rs::format_utc_timestamp` formats `TimestampMs` using `chrono::DateTime::from_timestamp_secs` (or `from_timestamp_millis` floored to whole seconds to preserve exact `div_euclid(1000)` semantics for pre-epoch timestamps) and `.format("%Y-%m-%d %H:%M:%S UTC")`, with no manual calendar math.
- `src/bin/mux_e2e/cli.rs::generate_default_run_id` formats `chrono::Utc::now().format("%Y%m%d-%H%M%S")` directly, deleting `unix_secs_to_utc_ymd_hms`.
- Output formatting for epoch, leap-day (`2024-02-29`), year-boundary, and negative/sub-second timestamps remains byte-for-byte identical to the previous implementation.

## Transition

- Add `chrono = { version = "0.4", default-features = false, features = ["clock", "std"] }` to `[dependencies]` in `Cargo.toml` and verify `Cargo.lock` introduces zero new package entries.
- Replace the manual civil-from-days math in `src/core/display/format.rs::format_utc_timestamp` with `chrono::DateTime` formatting while keeping the fallback safe under `unwrap_used`/`expect_used`/`panic` deny lints.
- Replace `unix_secs_to_utc_ymd_hms` in `src/bin/mux_e2e/cli.rs` with `chrono::Utc::now().format("%Y%m%d-%H%M%S")` in `generate_default_run_id`.
- Run `cargo test` and confirm all display formatting and `mux_e2e` CLI tests pass.
