---
state: implemented
needs:
  - config-yaml-and-env-typing
touches:
  - src/cli/launch.rs
  - src/launch/mod.rs
observed-commit: 3f9764e
---

# Launch inputs and unconditional config seam

## Observed state

In `src/cli/launch.rs:42-68`, `EffectiveConfig` and `bind_addr` are only loaded inside `if req.check_broker || use_pty_proxy`, leaving config values and `bind_addr` unavailable for Claude Code, Codex, OpenCode, or `--no-check-broker` invocations.
In `src/launch/mod.rs:257-328`, `build_launch_spec_with_inherited` extracts `--session-title` / `--name` flags, detects resume flags, resolves the initial session name, builds the startup prompt, and constructs the final harness `LaunchSpec` in one monolithic function.
Adding pre-launch session-name collision checks or interactive `/dev/tty` prompting on top of that structure would force callers to duplicate argument parsing or mutate an already-built `LaunchSpec`.

## Desired state

- `src/cli/launch.rs` loads `EffectiveConfig` and resolves `bind_addr` unconditionally at the top of `run`, keeping `--check-broker` strictly controlling whether `probe_healthz` executes while making `effective.config` and `bind_addr` available across all four harnesses (Antigravity, Claude Code, Codex, and OpenCode).
- `src/launch/mod.rs` splits `build_launch_spec_with_inherited` into two composable, pure functions:
  - `resolve_launch_inputs(harness, explicit_name, inherited_name, workspace, extra_args) -> LaunchInputs`, returning `filtered_extra_args`, `is_resuming`, and `initial_name: ResolvedName`.
  - `build_launch_spec(inputs, final_name, mode, bin_override) -> LaunchSpec`, assembling environment variables, harness arguments, prompt flags, and program path from the resolved inputs and finalized session name.
- `build_launch_spec_with_inherited` either becomes a thin wrapper over `resolve_launch_inputs` + `build_launch_spec` (if retained for callers/tests) or all callers migrate directly to the two-stage pipeline with identical output.
- Dry-run output, environment variables, argument ordering, and exit codes remain identical for every harness and flag combination.

## Transition

- Move `FlagOverrides::from(req.broker)`, `load_from_environment(...)`, and `effective.config.bind_addr()` to the top of `run` in `src/cli/launch.rs`, gating only `probe_healthz` on `req.check_broker`.
- Define `LaunchInputs` and `ResolvedName` in `src/launch/mod.rs` and implement pure `resolve_launch_inputs` and `build_launch_spec`.
- Route `src/cli/launch.rs` (and any thin compatibility wrapper `build_launch_spec_with_inherited`) through `resolve_launch_inputs` followed by `build_launch_spec`.
- Add unit tests in `src/launch/mod.rs` covering `resolve_launch_inputs` and `build_launch_spec` independently, including overriding `final_name` between the two stages, and verify `tests/launch_cli.rs` passes unchanged.
- Run `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check`.
