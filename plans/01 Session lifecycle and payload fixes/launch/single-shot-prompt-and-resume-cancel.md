---
state: implemented
needs: []
touches:
  - src/cli/launch/mod.rs
  - src/launch/mod.rs
  - src/launch/exit_banner.rs
  - src/launch/pty/io.rs
  - src/launch/pty/state_machine.rs
  - src/launch/stream_matcher.rs
  - src/hooks/antigravity/post_register.rs
  - src/hooks/antigravity/session_start.rs
  - src/hooks/antigravity/state_cache.rs
observed-commit: 48307bb
---

# Single-shot launch prompt and resumed exit auto-cancel

## Observed state

Two launch and exit lifecycle bugs affect interactive `agentelegraph launch agy` sessions:

- Users occasionally observe two back-to-back copies of `/agentelegraph register ...` concatenated in `agy`'s prompt box on startup.
  Although `step_pty` (`src/launch/pty/state_machine.rs`) transitions `PromptPhase` to absorbing `Done` and `StreamMatcher` (`src/launch/stream_matcher.rs`) is single-shot, `LaunchSpec::take_agy_interactive_prompt` (`src/launch/mod.rs`) only strips `--prompt-interactive` when it is the exact trailing two elements of `args`, leaving any non-trailing `--prompt-interactive`, `--prompt-interactive=...`, or `-i` flag intact on `agy`'s argv while `src/cli/launch/mod.rs` or wrapper re-entry can still deliver a prompt; additionally, `inject_prompt_into_pty` (`src/launch/pty/io.rs`) has no writer-side single-shot guard and writes bracketed paste immediately upon matching any marker in `AGY_PROMPT_READY_MARKERS` (`src/launch/exit_banner.rs`).
- On resumed `agy --continue` / `--resume` sessions, `/exit` can fail to cancel the parked `wait_for_message` listener:
  - `resolve_cancel_session_id` (`src/launch/pty/io.rs`) reads `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`AntigravityConversationState`) and checks only `state.session_id`, ignoring `state.title` even when `SessionStart` or `session-title` already cached the session's title and `ctx.session_name` is `None`.
  - In `run_pty_launch` (`src/launch/pty/io.rs`), when `exit_rx` completes before `banner_rx` is polled inside `tokio::select!`, the post-loop `banner_rx.try_recv()` drain records the surface mapping but does not invoke `cancel_agy_session_waiters` even when `cancel_phase` is still `CancelPhase::Armed`.
  - `evaluate_post_register_with_surface` (`src/hooks/antigravity/post_register.rs`) only unwraps specific `toolResponse`/`result`/`toolResult` envelope shapes (`session` + `session_secret`), so any slight variation in `agy`'s `PostToolUse` payload silently leaves `state.session_id` and `state.session_secret` uncached in `state_cache.rs`.

## Desired state

- `agentelegraph launch agy` guarantees strictly single-shot initial prompt delivery end-to-end:
  - `LaunchSpec::take_agy_interactive_prompt` strips any `--prompt-interactive <val>`, `--prompt-interactive=<val>`, or `-i <val>` / `-i=<val>` pair anywhere in `args` when PTY injection is active so `agy` never receives both a CLI interactive prompt and a PTY-injected prompt.
  - `step_pty` (`src/launch/pty/state_machine.rs`) and `inject_prompt_into_pty` (`src/launch/pty/io.rs`) enforce a strict single-shot invariant (including an `AtomicBool` guard on the PTY injection path and regression tests covering wrapper re-entry, non-trailing flags, and TUI/MCP race orderings) so two copies of `/agentelegraph register ...` can never be written to the PTY.
- PTY `/exit` auto-cancel resolves the exiting session reliably on both fresh and resumed `agy` sessions without ever cancelling sibling workspace listeners:
  - `resolve_cancel_session_id` resolves in deterministic priority order: cached `state.session_id`, then cached `state.title`, then `ctx.session_name`.
  - When `run_pty_launch` exits the `tokio::select!` loop via `exit_rx` while `cancel_phase` is still `CancelPhase::Armed`, the post-loop drain awaits `READER_DRAIN_TIMEOUT`, reads any `conversation_id` from `banner_rx.try_recv()`, records the surface mapping, and awaits `cancel_agy_session_waiters` before returning.
  - `antigravity-post-register` (`src/hooks/antigravity/post_register.rs`) and `antigravity-session-start` (`src/hooks/antigravity/session_start.rs`) reliably persist `session_id`, `session_secret`, and `title` into `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` across all observed `agy` `PostToolUse` envelope shapes (including nested JSON strings, `toolOutput`, and top-level/array content blocks).

## Transition

- Audit `src/cli/launch/mod.rs`, `src/launch/mod.rs`, `src/launch/pty/state_machine.rs`, `src/launch/pty/io.rs`, and `src/launch/exit_banner.rs` to trace every path that can pass or inject an initial prompt into `agy`, and reproduce the duplicate-prompt failure mode in a unit or PTY test.
- Generalize `LaunchSpec::take_agy_interactive_prompt` to strip interactive prompt flags regardless of position or `=`/`-i` form, add a writer-side single-shot `AtomicBool` guard in `inject_prompt_into_pty`, and verify `PromptReadyWatcher` does not fire prematurely before `agy`'s input box accepts input.
- Update `resolve_cancel_session_id` in `src/launch/pty/io.rs` to fall back from `state.session_id` to `state.title` (parsed via `SessionId::parse`) before falling back to `ctx.session_name`, and execute `cancel_agy_session_waiters` during the post-loop `banner_rx.try_recv()` drain whenever `cancel_phase.is_armed()`.
- Audit real `agy` `PostToolUse` hook payloads against `AntigravityPostToolUsePayload` and `unwrap_register_response_json` in `src/hooks/antigravity/post_register.rs`, adding support for any missing response wrapper keys while preserving `0o600` atomic writes in `src/hooks/antigravity/state_cache.rs`.
- Add regression tests in `src/launch/mod.rs`, `src/launch/pty/io.rs`, `src/launch/pty/state_machine.rs`, and `src/hooks/antigravity/post_register.rs` covering single-shot injection, `state.title` fallback cancellation, post-exit `banner_rx` drain cancellation, and `PostToolUse` credential caching, then run `cargo test`.
