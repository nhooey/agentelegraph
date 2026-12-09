---
state: proposed
needs: []
touches:
  - Cargo.toml
  - Cargo.lock
  - src/core/display/wrap.rs
  - src/core/display/table.rs
  - src/core/display/tests.rs
observed-commit: 61fc760
---

# Adopt textwrap and comfy-table for display rendering

## Observed state

Two display rendering modules hand-roll layout logic that mature crates handle with better Unicode accuracy:

- `src/core/display/wrap.rs` (297 LOC) hand-rolls plain-text and ANSI word splitting, column width accumulation, and long-word character breaking (`break_long_word`, `wrap_line_to_width`, `break_long_ansi_word`, `wrap_ansi_line_to_width`).
- `src/core/display/table.rs` (`format_sessions_with_style`) hand-rolls `┌─┬─┐` Unicode box-drawing borders and computes column widths using byte `.len()` rather than Unicode display width, misaligning wide characters or emoji in session IDs or workspace paths.

## Desired state

- `Cargo.toml` declares `textwrap` (with `unicode-width`) and `comfy-table` as direct dependencies.
- `src/core/display/wrap.rs` replaces manual word-splitting and long-word breaking with `textwrap::wrap` (configured with `Options::new(max_width).break_words(true)`), retaining only a small SGR-carryover pass over wrapped lines so ANSI color escapes reset cleanly before card borders and reopen on continuation lines.
- `src/core/display/table.rs::format_sessions_with_style` uses `comfy_table::Table` with `comfy_table::presets::UTF8_FULL`, right-aligned `Unread` cells, and conditional ANSI bold/cyan cell styling for `RenderTarget::Plain` and `RenderTarget::Terminal`, while keeping the compact GFM pipe table for `RenderTarget::Markdown`.
- Display width measurement uses Unicode column widths across both wrapped message cards and terminal session tables.

## Transition

- Add `textwrap` (with `unicode-width`) and `comfy-table` to `[dependencies]` in `Cargo.toml` and update `Cargo.lock`.
- Refactor `src/core/display/wrap.rs` to delegate plain and ANSI line wrapping to `textwrap::wrap`, removing `break_long_word`, `wrap_line_to_width`, `break_long_ansi_word`, and manual word-folding loops while preserving SGR carryover across wrapped lines.
- Refactor the `RenderTarget::Plain | RenderTarget::Terminal { .. }` branch of `src/core/display/table.rs::format_sessions_with_style` to build and render a `comfy_table::Table` with `presets::UTF8_FULL` and conditional `Attribute::Bold` / `Color::Cyan` styling when `color` is `true`.
- Update `src/core/display/tests.rs` for any minor `textwrap` or `comfy-table` formatting differences and add a Unicode/emoji cell alignment test for session tables.
- Run `cargo test` and `cargo clippy --all-targets --all-features -- -D warnings` to confirm zero regressions.
