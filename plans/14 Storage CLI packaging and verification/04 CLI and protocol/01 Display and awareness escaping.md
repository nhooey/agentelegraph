---
state: implemented
touches:
  - src/core/display/activity.rs
  - src/core/display/awareness.rs
  - src/core/display/card.rs
  - src/core/display/format.rs
  - src/core/display/mod.rs
  - src/core/display/table.rs
  - src/core/display/tool_card.rs
  - src/core/display/wrap.rs
  - src/core/display/tests.rs
  - src/core/display/snapshots/
  - src/bin/live_agents_test/report.rs
observed-commit: d0c971c
---

# Display ANSI stripping, Markdown escaping, awareness bounds, and shared table builder

## Observed state

`render_markdown`, `render_plain`, and `render_terminal(..., color: false)` (`src/core/display/card.rs`) pass untrusted peer `body_lines`/`badges`/`warnings` without `crate::util::ansi::strip_ansi`, `wrap_ansi_line_to_width` (`wrap.rs`) injects `\x1b[0m` under `NO_COLOR=1` while `next_sgr_state` misses compound resets such as `\x1b[0;32m`, `table.rs`/`activity.rs`/`format.rs` leave `|`, `` ` ``, and `\n` unescaped in Markdown tables and inline code spans, `awareness.rs` inflates `total_count`/`+N more` after `min_age_seconds` filters truncated slices and interpolates unbounded multiline `thread_id`, `tool_card.rs` ignores `deduplicated`/`reply_timed_out` and strips session columns, terminal render-target detection is duplicated across three helpers, and `src/bin/live_agents_test/report.rs` hand-rolls an ASCII table instead of using `comfy_table::Table`.

## Desired state

- `render_markdown`, `render_plain`, and `render_terminal(..., color: false)` strip ANSI escapes from peer-supplied content via `crate::util::ansi::strip_ansi`, `wrap_ansi_line_to_width` emits zero SGR resets when `color` is `false`, and `next_sgr_state` parses parameter `0` inside compound SGR sequences (`\x1b[0;32m`).
- Shared Markdown escaping helpers sanitize `|`, `` ` ``, and `\n` inside `thread_id`, `workspace`, `conversation_id`, and `vendor` across `table.rs`, `activity.rs`, and `format.rs`.
- `awareness.rs` clamps `total_count = eligible.len()` whenever `min_age_seconds` filters out entries from a truncated oldest-first slice, and collapses newlines while capping width on `thread_id` in awareness footers.
- `tool_card.rs` surfaces `deduplicated` and `reply_timed_out` states and preserves session table columns; one consolidated render-target / table-color detector and shared `comfy_table::Table` builder serve both core display and `src/bin/live_agents_test/report.rs`.

### Check

- Unit and `insta` snapshot tests in `src/core/display/tests.rs` verify ANSI stripping on `Plain`/`Markdown`/`color: false`, zero `\x1b[0m` under `color: false`, compound SGR reset handling, escaped `|` / `` ` `` / `\n` in GFM tables and code spans, exact `caller_awareness` overflow counts and single-line capped `thread_id`, and `tool_card` `deduplicated` / `reply_timed_out` rendering.
- `cargo test --workspace` passes all display and `live_agents_test` report tests cleanly.

## Transition

1. Consolidate render-target detection and a shared `comfy_table::Table` builder in `src/core/display/mod.rs` and `table.rs`, migrating `src/bin/live_agents_test/report.rs` off its hand-rolled ASCII table.
2. Fix ANSI stripping via `crate::util::ansi::strip_ansi`, `color: false` wrapping, and compound SGR parsing in `card.rs` and `wrap.rs`, and add shared Markdown table/code escaping across `table.rs`, `activity.rs`, and `format.rs`.
3. Fix `awareness.rs` overflow clamping and `thread_id` normalization, and add `deduplicated` / `reply_timed_out` / session-column handling in `tool_card.rs`.
4. Add unit and `insta` snapshot regressions in `src/core/display/tests.rs` and refresh affected snapshots.
