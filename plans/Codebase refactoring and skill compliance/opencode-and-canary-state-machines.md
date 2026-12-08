---
state: implemented
needs: []
touches:
  - plugins/opencode/agentelegraph.ts
  - src/bin/check_agy_workarounds.rs
observed-commit: 3f9764e
---

# OpenCode listener and workaround canary state machines

## Observed state

In `plugins/opencode/agentelegraph.ts:420-557`, the background MCP listener loop coordinates connection, backoff, and shutdown across four mutable variables and five duplicated retry blocks, making reconnection invariants difficult to audit.
In `src/bin/check_agy_workarounds.rs:1054-1197`, `run_exit_hang_probe` and its observation structs conflate probe execution stages, outcomes, and JSON telemetry fields inside a 1,558-line single-file binary.

## Desired state

- `plugins/opencode/agentelegraph.ts` models the background MCP listener lifecycle with an explicit `ListenerState` discriminated union (`disconnected | connected | backing_off | stopped`) and pure `onFailure` and `onEnvelope` transition helpers, eliminating the duplicated retry blocks and implicit flag coupling.
- `src/bin/check_agy_workarounds.rs` models the exit-hang probe with explicit `ExitHangStage` and `ExitHangOutcome` ADTs, keeping observation structs strictly as read-only JSON telemetry views serialized for `--json` output.
- The 1,558-line `src/bin/check_agy_workarounds.rs` binary is decomposed into focused submodules (such as CLI parsing, mock MCP server, probe state machines, and JSON reporting) while preserving the exact CLI interface, exit codes (`0` still broken, `1` fixed, `2` inconclusive), and `--dry-run --json` output schema checked by `flake.nix`.

## Transition

- Define the `ListenerState` discriminated union (`disconnected | connected | backing_off | stopped`) and pure `onFailure` / `onEnvelope` transition functions in `plugins/opencode/agentelegraph.ts`, refactoring the loop at lines `420-557` to execute transitions cleanly.
- Define `ExitHangStage` and `ExitHangOutcome` ADTs for `run_exit_hang_probe` in `src/bin/check_agy_workarounds.rs:1054-1197`, decoupling probe control flow from JSON observation serialization.
- Split `src/bin/check_agy_workarounds.rs` into clean submodules under `src/bin/check_agy_workarounds/` (keeping the binary target name `check-agy-workarounds` unchanged).
- Add unit tests for `ExitHangStage`/`ExitHangOutcome` transitions and verify `tests/upstream_workaround_canaries.rs` and `nix flake check` (`agy-workaround-canary` and `opencode-plugin`) pass cleanly.
