---
state: proposed
needs:
  - config-yaml-and-env-typing
  - shared-xdg-and-hook-seams
  - launch-inputs-and-config-seam
  - pty-and-stream-state-machines
observed-commit: 3f9764e
---

# Preparatory refactoring before launch UX

## Observed state

Several modules touched by upcoming launch UX and startup work currently mix structural limitations with existing runtime logic.
`src/config/mod.rs` represents environment override types with a boolean `is_int` flag, supports only two-segment dotted keys in `set_dotted_key`, discards underlying `IpAddr` and `u64` parse errors, and emits flat dotted keys in `EffectiveConfig::render_with_provenance` that `load_config` rejects with `UnknownKey`.
XDG path resolution and non-empty environment lookups are duplicated across `src/config/mod.rs`, `src/hooks/claude.rs`, and `src/hooks/timing.rs`, while `src/hooks/antigravity.rs` and `src/hooks/claude.rs` inline imperative decision branches that cannot be reused by upcoming `SessionStart` hooks.
`src/cli/launch.rs` only loads `EffectiveConfig` when `--check-broker` or PTY proxying is active, and `src/launch/mod.rs` couples argument extraction with command assembly inside `build_launch_spec_with_inherited`.
`src/launch/pty.rs` coordinates prompt injection and cancellation with nine mutable variables across eight `tokio::select!` arms, and `src/launch/exit_banner.rs` duplicates stream-matching state between `ExitBannerWatcher` and `PromptReadyWatcher`.

## Non-goals

- Adding user-facing launch UX features such as new `launch.*` config keys, interactive collision prompts, or Antigravity `SessionStart` registration belongs to "Launch UX and startup improvements", not this preparatory plan.
- Broader library replacements, `DisplayFormat` default removal, broker or OpenCode state machines, and shell or Nix hygiene belong to [Codebase refactoring and skill compliance](../Codebase%20refactoring%20and%20skill%20compliance/README.md).
- Changing on-disk config formats, external harness JSON manifests, hook stdin/stdout JSON envelopes, or CLI flags is out of scope; every pull request in this plan is behavior-preserving.

## Rabbit holes

- Do not replace pure-`std` XDG resolution with the `dirs` crate, because `dirs` resolves macOS configuration paths to `~/Library/Application Support` and breaks the `$XDG_CONFIG_HOME` and `~/.config` contract.
- Do not rewrite `tokio::select!` in `src/launch/pty.rs` without a `proptest` sequence oracle comparing transitions across random event interleavings, because subtle ordering bugs between `TuiReady`, `McpReady`, `FallbackExpired`, `ExitBanner`, and POSIX signals can hang or drop prompt injection.

## Desired state

- Configuration layering supports typed `String`, `U64`, and `Bool` environment overrides, arbitrary-depth recursive dotted keys, preserved parse error causes, and valid nested YAML output from `agentelegraph config show` that round-trips cleanly through `load_config`.
- Pure-`std` XDG and non-empty environment helpers live in one shared `src/util/xdg.rs` module, `ConversationServiceEnv` supports fallback conversation IDs from hook payloads, and Antigravity and Claude Code hook decisions are expressed as pure, unit-testable functions.
- `src/cli/launch.rs` loads `EffectiveConfig` unconditionally for all harnesses, and `src/launch/mod.rs` separates pure input resolution (`resolve_launch_inputs`) from command assembly (`build_launch_spec`).
- `src/launch/pty.rs` drives prompt injection and cancellation through exhaustive `PromptPhase` and `CancelPhase` state machines verified by a `proptest` sequence oracle, and `src/launch/exit_banner.rs` consolidates stream pattern watching into a single `StreamMatcher`.

### Check

- `cargo test` passes all existing unit, integration, and new round-trip and `proptest` state-machine tests with zero behavioral regressions.
- `cargo clippy --all-targets -- --deny warnings` passes cleanly.
- `nix flake check` passes all Rust, shellcheck, formatting, and Nix module checks.
