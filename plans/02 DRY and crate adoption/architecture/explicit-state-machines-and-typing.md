---
state: implemented
needs:
  - atomic-fs-and-path-helpers
  - shared-mcp-http-client
touches:
  - src/launch/pty/io.rs
  - src/launch/pty/state_machine.rs
  - src/hooks/antigravity/mod.rs
  - src/hooks/antigravity/session_start.rs
  - src/hooks/antigravity/pre_register.rs
  - src/hooks/antigravity/post_register.rs
  - src/hooks/antigravity/prompt_submit.rs
  - src/hooks/antigravity/state_cache.rs
  - src/hooks/antigravity/stop.rs
  - src/core/mod.rs
  - src/core/env.rs
  - src/core/harness.rs
  - src/setup/mod.rs
  - src/cli/config/setup.rs
  - src/cli/broker/credentials.rs
  - src/cli/daemon/push_bridge.rs
  - src/cli/harness/hook/antigravity.rs
  - src/cli/harness/launch/mod.rs
  - src/cli/harness/session_title.rs
  - src/bin/mux_e2e/cli.rs
  - src/bin/mux_e2e/main.rs
  - src/bin/mux_e2e/mock_peer.rs
  - src/bin/mux_e2e/mux_tmux.rs
  - src/bin/mux_e2e/reconcile.rs
  - src/bin/mux_e2e/state.rs
  - src/bin/mux_e2e/teardown.rs
  - src/bin/mux_e2e/verify.rs
---

# Explicit state machines and domain typing

## Observed state

Several launch, hook, setup, and end-to-end driver modules still encode lifecycle states with scattered booleans, raw `String` identifiers, or side effects interleaved with decision logic:

- `src/launch/pty/io.rs` tracks exit-banner recording in a separate `recorded_exit_banner_conv` boolean alongside `CancelPhase`, keeps a redundant `prompt_injected: AtomicBool`, and passes eight positional arguments to `drain_post_exit_banner`.
- `src/hooks/antigravity/session_start.rs` branches implicitly on `launch_name.is_some()` and `has_cached_title` rather than an explicit mode enum and pure planner.
- `src/hooks/antigravity/pre_register.rs` interleaves async I/O with decision logic and repeats `maybe_inject_cached_secret` across multiple branches.
- `src/hooks/antigravity/state_cache.rs` stores raw `String` fields in `AntigravityConversationState` and encodes multiplexer surfaces as `"cmux:..."` and `"tmux:..."` strings.
- Canonical `AGENTELEGRAPH_*` environment variable names and `SCRUBBED_ROLE_ENV_VARS` are scattered across modules instead of composed from one shared table.
- `src/setup/mod.rs` performs filesystem reads inside `plan_setup`, preventing pure unit testing of OpenCode configuration merges.
- `src/bin/mux_e2e/verify.rs`, `src/bin/mux_e2e/state.rs`, and `src/bin/mux_e2e/mock_peer.rs` use ad-hoc booleans, raw JSON values, and stringly typed paths and harness names.

## Desired state

- `src/launch/pty/io.rs` encodes exit-banner surface recording inside `CancelPhase::Triggered { recorded_surface: bool }`, omits any redundant `prompt_injected: AtomicBool`, and passes a typed `PostExitDrainCtx` struct to `drain_post_exit_banner`.
- `src/hooks/antigravity/session_start.rs` models startup intent through an explicit `SessionStartMode` enum and a pure `plan_session_start` function separated from effect execution.
- `src/hooks/antigravity/pre_register.rs` separates a pure `decide_pre_register` decision core from a thin async effect shell, handling cached secret injection in one place without duplicated branches.
- `src/hooks/antigravity/state_cache.rs` types `AntigravityConversationState` with `ConversationId`, `SessionId`, and `SessionSecret`, and models multiplexer surfaces with `enum SurfaceKey { Cmux(String), Tmux(String) }`.
- `src/core/env.rs` (or `src/core/harness.rs`) defines canonical `ENV_*` constants and composes `SCRUBBED_ROLE_ENV_VARS` directly from those constants.
- `plan_setup` in `src/setup/mod.rs` is pure and accepts `existing_opencode_json: Option<&str>` instead of reading the filesystem directly.
- `src/bin/mux_e2e/verify.rs`, `src/bin/mux_e2e/state.rs`, and `src/bin/mux_e2e/mock_peer.rs` model state and payloads with explicit types:
  - `AckScreenState` and `AckWaitPhase` in `verify.rs`
  - `PaneLiveness`, `ProcessStatus`, and `DesiredSpec` using `PathBuf` and `Harness` in `state.rs`
  - `LoopControl` and typed MCP DTOs in `mock_peer.rs`

## Transition

- Refactor `src/launch/pty/io.rs` and `src/launch/pty/state_machine.rs` to fold `recorded_exit_banner_conv` into `CancelPhase::Triggered { recorded_surface: bool }`, remove `prompt_injected: AtomicBool`, and introduce `PostExitDrainCtx`.
- Introduce `SessionStartMode` and extract pure `plan_session_start` in `src/hooks/antigravity/session_start.rs`.
- Extract pure `decide_pre_register` and a thin async effect shell in `src/hooks/antigravity/pre_register.rs`, consolidating the repeated `maybe_inject_cached_secret` branches.
- Convert `AntigravityConversationState` fields in `src/hooks/antigravity/state_cache.rs` to `ConversationId`, `SessionId`, `SessionSecret`, and `SurfaceKey { Cmux(String), Tmux(String) }` while preserving on-disk JSON serialization compatibility.
- Centralize canonical `ENV_*` constants in `src/core/env.rs` (or `src/core/harness.rs`) and build `SCRUBBED_ROLE_ENV_VARS` from them.
- Inject `existing_opencode_json: Option<&str>` into `plan_setup` in `src/setup/mod.rs` so planning has zero filesystem I/O.
- Introduce `AckScreenState`, `AckWaitPhase`, `PaneLiveness`, `ProcessStatus`, `LoopControl`, typed MCP DTOs, and typed `DesiredSpec` (`PathBuf`, `Harness`) across `src/bin/mux_e2e/{verify,state,mock_peer}.rs`.
- Run `cargo test` and `cargo clippy --all-targets --all-features -- -D warnings` to verify zero behavioral regressions.
