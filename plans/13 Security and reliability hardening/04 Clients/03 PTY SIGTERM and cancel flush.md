---
state: implemented
needs:
  - http-middleware-and-cancel-auth
  - unified-credential-store-and-patcher
touches:
  - src/launch/pty/state_machine.rs
  - src/launch/pty/state_machine/tests.rs
  - src/launch/pty/io.rs
  - src/launch/pty/cancel.rs
  - src/launch/pty/mod.rs
  - src/launch/pty/tests.rs
observed-commit: d0c971c
---

# Antigravity PTY SIGTERM deadlock fix, cancel flush, and prompt-origin safety

## Observed state

On `SIGTERM`/`SIGHUP`, `step_pty` (`src/launch/pty/state_machine.rs`) disarms `CancelPhase` even when `ctx.session_name` is `None` (resumed `--continue` sessions), causing `src/launch/pty/io.rs` to ignore the later `ExitBanner { conversation_id }` and deadlock `agy` on its parked `wait`; `spawn_cancel_waiters` (`src/launch/pty/cancel.rs`) detaches a `tokio::spawn` handle that drops when `run_pty_launch` exits quickly; and delayed `\r` injection (`src/launch/pty/io.rs`) skips re-checking `user_input_seen` and lets early keypresses cancel explicit `-i` user prompts alongside auto-injected `/agentelegraph register` prompts.

## Desired state

- `CancelPhase` tracks `cancelled_session: bool` independently from `signal_forwarded`, so `ExitBanner { conversation_id }` triggers authenticated waiter cancellation whenever an earlier signal had no resolved `session_id`.
- `run_pty_launch` retains any in-flight cancel HTTP task handle and awaits completion (bounded by `CANCEL_HTTP_TIMEOUT`) before returning, resolving `session_secret` from `src/hooks/state_store.rs` by either `conversation_id` or `session_name`.
- Prompt injection tags prompt origin (`AutoRegister` vs. `ExplicitUser`), re-checks `user_input_seen` immediately before sending the delayed `\r`, tracks/aborts the delayed newline task cleanly, and never cancels explicit `-i` user prompts on early user keypresses.

### Check

- Deterministic state-machine tests in `src/launch/pty/state_machine/tests.rs` verify `SigTerm`/`SigHup` followed by `ExitBanner { conversation_id }` cancels the resumed session's waiter cleanly.
- PTY integration tests in `src/launch/pty/tests.rs` verify the cancel HTTP request completes before `run_pty_launch` returns with authenticated credentials and that early keypresses cancel auto-injected prompts without dropping explicit `-i` prompts.

## Transition

1. Split `signal_forwarded` and `cancelled_session` state transitions in `src/launch/pty/state_machine.rs` and keep `banner_rx` enabled in `src/launch/pty/io.rs` until a session has actually been cancelled or the PTY stream closes.
2. Return and track the cancel `JoinHandle` from `src/launch/pty/cancel.rs`, resolve cached `session_secret` through `src/hooks/state_store.rs`, and await the handle bounded by `CANCEL_HTTP_TIMEOUT` before exiting `run_pty_launch`.
3. Tag prompt origin and re-check `user_input_seen` / track the delayed `\r` handle in `src/launch/pty/io.rs` and `src/launch/pty/mod.rs`.
4. Add `SigTerm`/`SigHup` + `ExitBanner`, cancel-flush, and prompt-origin tests in `src/launch/pty/state_machine/tests.rs` and `src/launch/pty/tests.rs`.
