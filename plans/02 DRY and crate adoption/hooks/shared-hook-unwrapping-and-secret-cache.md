---
state: implemented
needs:
  - atomic-fs-and-path-helpers
touches:
  - src/hooks/mod.rs
  - src/hooks/timing.rs
  - src/hooks/unwrap.rs
  - src/hooks/claude/mod.rs
  - src/hooks/claude/pre_register.rs
  - src/hooks/claude/post_register.rs
  - src/hooks/claude/post_wait.rs
  - src/hooks/claude/prompt_submit.rs
  - src/hooks/antigravity/post_register.rs
  - src/hooks/antigravity/prompt_submit.rs
---

# Shared hook unwrapping and prompt timing

## Observed state

Claude Code and Antigravity hooks duplicate three pieces of pure hook-evaluation logic:

- Recursive MCP tool-response JSON unwrapping is implemented twice: `unwrap_tool_response_json_matching` + `extract_from_content_blocks` in `src/hooks/claude/mod.rs`, and a depth-bounded recursive variant `unwrap_register_response_json` + `extract_register_from_blocks` in `src/hooks/antigravity/post_register.rs` that also unwraps `"result"`, `"output"`, `"response"`, and `"text"` wrapper keys.
- Prompt-submit register-timing recording is duplicated between `src/hooks/claude/prompt_submit.rs::handle_prompt_submit_with_dir` and `src/hooks/antigravity/prompt_submit.rs::handle_prompt_submit_with_dir` (parsing `/agentelegraph register`, trimming workspace, constructing `RegisterTimingRecord`, and calling `record_register_timing`).
- `src/hooks/claude/mod.rs` defines a private `normalize_register_mode(&str) -> Option<&'static str>` that duplicates `crate::core::RegisterMode::parse` and `RegisterMode::as_str`.

## Desired state

- `src/hooks/mod.rs` provides a single depth-bounded recursive `unwrap_tool_response_json_matching<F>(value: &Value, matches: F) -> Option<Value>` helper handling direct objects, `"content"` text blocks, nested wrapper keys (`"result"`, `"output"`, `"response"`, `"text"`), arrays, and JSON-encoded strings with bounded recursion depth.
- `src/hooks/mod.rs` (or `src/hooks/timing.rs`) provides a shared `record_prompt_submit_timing(timing_dir: Option<&Path>, prompt: Option<&str>, workspace: Option<&str>, conversation_id: Option<String>, now_ms: i64, dedupe_conversation: bool) -> bool` helper used by both `claude::prompt_submit` and `antigravity::prompt_submit`.
- `src/hooks/claude/mod.rs` delegates register-mode normalization to `RegisterMode::parse(raw).ok().map(RegisterMode::as_str)` with zero private `normalize_register_mode` copy.
- Both Claude (`post_register`, `post_wait`) and Antigravity (`post_register`) call the shared `unwrap_tool_response_json_matching` helper with zero duplicate unwrapping code.

## Transition

- Add depth-bounded `unwrap_tool_response_json_matching` and `record_prompt_submit_timing` to `src/hooks/mod.rs` (with unit tests covering direct objects, nested JSON strings, MCP `content` blocks, wrapper keys, and recursion depth caps).
- Update `src/hooks/claude/mod.rs`, `src/hooks/claude/post_register.rs`, `src/hooks/claude/post_wait.rs`, and `src/hooks/antigravity/post_register.rs` to call `crate::hooks::unwrap_tool_response_json_matching`.
- Update `src/hooks/claude/prompt_submit.rs` and `src/hooks/antigravity/prompt_submit.rs` to extract their harness-specific payload fields and delegate to `record_prompt_submit_timing`.
- Replace `normalize_register_mode` in `src/hooks/claude/mod.rs` with `crate::core::RegisterMode::parse`.
- Run `cargo test` and verify all Claude and Antigravity hook tests pass.
