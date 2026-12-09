---
state: proposed
needs: []
touches:
  - Cargo.toml
  - Cargo.lock
  - src/util/ansi.rs
  - src/util/xdg.rs
  - src/launch/stream_matcher.rs
  - src/launch/exit_banner.rs
observed-commit: 61fc760
---

# Adopt anstyle-parse and etcetera

## Observed state

Two platform and terminal utility modules hand-roll logic covered by focused crates:

- `src/util/ansi.rs` (154 LOC) implements a custom 6-state byte state machine (`AnsiState`) for CSI, OSC, and charset escape stripping, even though `anstyle-parse` is already compiled in `Cargo.lock` as a transitive dependency of `clap`.
- `src/util/xdg.rs` (257 LOC) hand-rolls process-environment `$XDG_CONFIG_HOME`, `$XDG_CACHE_HOME`, and `$XDG_STATE_HOME` resolution with `$HOME` fallbacks in `app_config_dir`, `app_cache_dir`, and `app_state_dir`.

## Desired state

- `Cargo.toml` promotes `anstyle-parse` from a transitive lockfile dependency to a direct dependency and adds `etcetera` as a direct dependency.
- `src/util/ansi.rs` replaces the hand-rolled `AnsiState` state machine with `anstyle_parse::Parser` (providing full VT100/CSI/OSC/DCS/charset coverage):
  - `AnsiStripper` wraps `anstyle_parse::Parser` with a minimal `Perform` sink that forwards printable text and control bytes (such as `\r`, `\n`, `\t`) while dropping escape sequences across arbitrary PTY read chunk boundaries.
  - `strip_ansi_bytes` and `strip_ansi` drive `AnsiStripper` over input slices with zero hand-rolled escape parsing.
  - `src/launch/stream_matcher.rs` and `src/launch/exit_banner.rs` consume stripped bytes from `AnsiStripper` cleanly across arbitrary chunk boundaries (including multi-byte UTF-8 sequences).
- `src/util/xdg.rs` delegates `app_config_dir`, `app_cache_dir`, and `app_state_dir` to `etcetera::base_strategy::Xdg::new()` (`config_dir`, `cache_dir`, `state_dir` joined with `APP_DIR_NAME`), enforcing identical XDG Base Directory paths on macOS and Linux while retaining `resolve_app_config_dir` (and `non_empty_trimmed`, `read_non_empty_env`, `sanitize_filename_component`) for pure hermetic config-path tests in `src/config/mod.rs`.

## Transition

- Add `anstyle-parse` and `etcetera` to `[dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Re-implement `AnsiStripper`, `strip_ansi_bytes`, and `strip_ansi` in `src/util/ansi.rs` on top of `anstyle_parse::Parser` (updating `AnsiStripper` to emit stripped bytes into a slice/buffer or callback so multi-byte UTF-8 sequences work cleanly across chunk boundaries), and update `src/launch/stream_matcher.rs` and `src/launch/exit_banner.rs` callers.
- Migrate `app_config_dir`, `app_cache_dir`, and `app_state_dir` in `src/util/xdg.rs` to `etcetera::base_strategy::Xdg::new()` while preserving the pure injectable `resolve_app_config_dir` seam used by `src/config/mod.rs`.
- Run `cargo test` and verify all ANSI stripping, PTY stream-matcher, exit-banner, XDG, hook, and config tests pass.
