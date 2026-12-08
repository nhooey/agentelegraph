---
state: implemented
needs: []
touches:
  - src/launch/pty.rs
  - src/launch/exit_banner.rs
  - Cargo.toml
observed-commit: 3f9764e
---

# PTY and stream-watcher explicit state machines

## Observed state

In `src/launch/pty.rs:435-542`, the PTY proxy event loop tracks prompt injection and waiter cancellation across eight `tokio::select!` arms using nine separate mutable variables (`cancel_fired`, `banner_pending`, `pending_prompt`, `mcp_poll_handle`, `prompt_ready_pending`, `mcp_ready_pending`, `tui_ready`, `mcp_ready`, and `fallback_sleep`).
Legal combinations of those booleans and options are enforced only by convention across branches, making it difficult to reason about edge-case interleavings or safely add new startup states.
In `src/launch/exit_banner.rs:90-222`, `ExitBannerWatcher` and `PromptReadyWatcher` duplicate the same tail-buffer, `AnsiStripper`, and triggered-flag byte-stream scanning logic.

## Desired state

- `src/launch/pty.rs` replaces the nine mutable flags and options with explicit algebraic state types and a pure transition function:
  - `PromptPhase`: `Disabled`, `WaitingBoth { prompt }`, `WaitingMcp { prompt }`, `WaitingTui { prompt }`, and `Done`.
  - `CancelPhase`: `Armed` and `Fired`.
  - `PtyEvent` covering `TuiReady`, `McpReady`, `FallbackExpired`, `ExitBanner`, `SigTerm`, `SigHup`, and `SigWinch` (or signal variants).
  - `PtyEffect` representing side effects (`StartFallbackTimer`, `CancelFallbackTimer`, `AbortMcpPoller`, `InjectPrompt(String)`, `TriggerCancel`, `ForwardSignal(Signal)`, `ResizePty`).
  - `step_pty(prompt: PromptPhase, cancel: CancelPhase, ev: PtyEvent) -> (PromptPhase, CancelPhase, Vec<PtyEffect>)` with exhaustive matching and no `_` catch-all arm.
- The `tokio::select!` loop in `src/launch/pty.rs` becomes a thin I/O adapter that translates channel and signal wakeups into `PtyEvent`, invokes `step_pty`, and executes the returned `PtyEffect` list.
- `src/launch/exit_banner.rs` unifies `ExitBannerWatcher` and `PromptReadyWatcher` into a single generic or predicate-parameterized `StreamMatcher` backed by `enum MatcherState { Watching { tail: Vec<u8>, ansi: AnsiStripper }, Triggered }`.
- A `proptest` state-machine sequence oracle exercises random interleavings of `TuiReady`, `McpReady`, `FallbackExpired`, `ExitBanner`, `SigTerm`, and `SigHup` to prove behavioral equivalence with the prior transition semantics and verify that no illegal state or double-injection/double-cancel effect is reachable.
- Any newly reachable match arms exposed by exhaustive matching undergo explicit differential review and targeted unit tests.

## Transition

- Define `PromptPhase`, `CancelPhase`, `PtyEvent`, `PtyEffect`, and pure `step_pty` in `src/launch/pty.rs` with exhaustive `match` arms (no `_` catch-all).
- Refactor the `tokio::select!` loop in `src/launch/pty.rs:435-542` to derive guard conditions directly from `PromptPhase` and `CancelPhase` and execute `PtyEffect` actions returned by `step_pty`.
- Unify `ExitBannerWatcher` and `PromptReadyWatcher` in `src/launch/exit_banner.rs:90-222` onto `StreamMatcher` with `enum MatcherState { Watching { tail: Vec<u8>, ansi: AnsiStripper }, Triggered }`.
- Add `proptest` as a dev-dependency in `Cargo.toml` (if not already present) and write a `proptest` sequence-oracle test in `src/launch/pty.rs` asserting single-injection, single-cancellation, poller-cleanup, and fallback-timer invariants across arbitrary event sequences, alongside differential unit tests for newly explicit arms.
- Run `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check`.
