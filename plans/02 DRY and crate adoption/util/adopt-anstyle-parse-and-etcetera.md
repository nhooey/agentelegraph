---
state: implemented
needs: []
touches:
  - Cargo.toml
  - Cargo.lock
  - src/util/ansi.rs
  - src/util/xdg.rs
  - src/launch/stream_matcher.rs
  - src/launch/exit_banner.rs
observed-commit: 9c9f6b6
---

# Adopt anstyle-parse and etcetera

## Observed state

Two platform and terminal utility modules hand-roll logic covered by crates already present in `Cargo.lock`:

- `src/util/ansi.rs` implements a custom 6-state byte state machine (`AnsiState`) for CSI, OSC, and charset escape stripping, even though `anstyle-parse` is already compiled in `Cargo.lock` as a transitive dependency of `clap`.
- `src/util/xdg.rs` already dropped config-dir resolution in favor of `cli-plugin-config::xdg_config_path` (which uses `etcetera`), but still hand-rolls process-environment `$XDG_CACHE_HOME` and `$XDG_STATE_HOME` resolution with `$HOME` fallbacks in `app_cache_dir` and `app_state_dir`.

## Desired state

- `Cargo.toml` declares `anstyle-parse` and `etcetera` as direct dependencies.
- `src/util/ansi.rs` backs ANSI stripping with `anstyle_parse::Parser` (providing full VT100/CSI/OSC/DCS/charset coverage):
  - `AnsiStripper` wraps `anstyle_parse::Parser` with a minimal `Perform` sink that forwards printable text and control bytes (such as `\r`, `\n`, `\t`) while dropping escape sequences across arbitrary PTY read chunk boundaries.
  - `strip_ansi_bytes` and `strip_ansi` drive `AnsiStripper` over input slices with zero hand-rolled escape parsing.
  - `src/launch/stream_matcher.rs` and `src/launch/exit_banner.rs` consume stripped bytes from `AnsiStripper` cleanly across arbitrary chunk boundaries (including multi-byte UTF-8 sequences).
- `src/util/xdg.rs` delegates `app_cache_dir` and `app_state_dir` to `etcetera::base_strategy::Xdg::new()` (`cache_dir` and `state_dir` joined with `APP_DIR_NAME`), enforcing identical XDG Base Directory paths on macOS and Linux while retaining pure injectable helpers (`resolve_app_cache_dir`, `resolve_app_state_dir`, `non_empty_trimmed`, `read_non_empty_env`, `sanitize_filename_component`) for hermetic unit tests.

## Transition

- Add `anstyle-parse` and `etcetera` to `[dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Re-implement `AnsiStripper`, `strip_ansi_bytes`, and `strip_ansi` in `src/util/ansi.rs` on top of `anstyle_parse::Parser` (updating `AnsiStripper` to emit stripped bytes into a slice/buffer or callback so multi-byte UTF-8 sequences work cleanly across chunk boundaries), and update `src/launch/stream_matcher.rs` and `src/launch/exit_banner.rs` callers.
- Migrate `app_cache_dir` and `app_state_dir` in `src/util/xdg.rs` to `etcetera::base_strategy::Xdg::new()` while preserving the pure injectable resolvers used by unit tests.
- Run `cargo test` and verify all ANSI stripping, PTY stream-matcher, exit-banner, XDG, hook, and config tests pass.
