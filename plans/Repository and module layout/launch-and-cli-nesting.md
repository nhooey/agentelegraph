---
state: implemented
needs: []
touches:
  - src/launch/
  - src/cli/
observed-commit: a92ea30
---

# Nested launch orchestration and CLI subcommands

## Observed state

`src/launch/mod.rs` (1,297 lines; 6 recent commits) and `src/cli/launch.rs` (750 lines; 6 recent commits) are the hottest merge-conflict files in the repository.
`src/launch/pty.rs` (1,313 lines) interleaves pure PTY state-machine transitions, stream pattern matching, and OS PTY I/O in one file, while `src/launch/mod.rs` mixes input extraction, launch spec construction, and execution helpers.

## Desired state

- `src/launch/pty.rs` is split into a nested directory module preserving all public re-exports in `src/launch/pty/mod.rs`:
  - `src/launch/pty/mod.rs`: public PTY runner entrypoints and `pub use` re-exports.
  - `src/launch/pty/state_machine.rs`: pure PTY lifecycle and prompt-injection state transitions with unit tests.
  - `src/launch/pty/io.rs`: OS PTY allocation, signal forwarding, and async reader/writer loops.
- `src/launch/` groups launch responsibilities cleanly into focused sibling modules preserving all `crate::launch::*` re-exports:
  - `src/launch/mod.rs`: high-level orchestration and `pub use` re-exports.
  - `src/launch/inputs.rs`: CLI/env/config input normalization and resume-flag detection.
  - `src/launch/prompt.rs`: interactive session-name prompting (already separated).
  - `src/launch/mux_title.rs`: multiplexer title synchronization seam (already separated; later backed by `plans/Plugins/`).
  - `src/launch/stream_matcher.rs`: PTY output stream pattern matching.
  - `src/launch/exit_banner.rs`: exit summary banner rendering (already separated).
- `src/cli/` keeps `src/cli/mod.rs` focused on Clap definitions and top-level dispatch, with each subcommand isolated in its own focused module (splitting `src/cli/launch.rs` into `src/cli/launch/{mod.rs, ...}` if pre-launch prompting and dry-run rendering warrant separation).
- All existing imports (`crate::launch::*`, `crate::cli::*`) continue to compile without caller changes.

## Transition

- Convert `src/launch/pty.rs` into `src/launch/pty/{mod.rs, state_machine.rs, io.rs}` and extract `src/launch/inputs.rs` and `src/launch/stream_matcher.rs` from `src/launch/mod.rs` and `src/launch/pty.rs` with zero behavioral changes.
- Ensure `src/cli/` subcommands stay cleanly scoped per subcommand with `pub use` re-exports preserved in `src/launch/mod.rs` and `src/cli/mod.rs`.
- Verify `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check` pass cleanly.
