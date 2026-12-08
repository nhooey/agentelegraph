# Preparatory refactoring before launch UX

This plan defines tightly scoped, behavior-preserving preparatory pull requests that establish clean configuration, hook, launch-input, and PTY state-machine seams before implementing "Launch UX and startup improvements".
Landing these structural seams ahead of launch UX work prevents feature diffs from tangling with config-typing fixes, duplicated XDG path resolution, argument-parsing rewrites, and ad-hoc PTY flag mutations.

## Execution order

Three pull requests have no prerequisites and can proceed in parallel, while the launch-input and config-seam pull request depends on typed YAML and environment overrides landing first.

- **Wave 1 (parallel):**
  - [config-yaml-and-env-typing.md](config-yaml-and-env-typing.md): typed environment overrides (`String`, `U64`, `Bool`), recursive dotted-key merging, nested YAML `config show` provenance output with round-trip verification, preserved parse error causes, and the YAML configuration audit boundary.
  - [shared-xdg-and-hook-seams.md](shared-xdg-and-hook-seams.md): shared pure-`std` XDG and non-empty environment helpers, `ConversationServiceEnv` fallback conversation ID support, and pure hook decision helpers for Antigravity and Claude Code.
  - [pty-and-stream-state-machines.md](pty-and-stream-state-machines.md): exhaustive `PromptPhase` and `CancelPhase` PTY state machine with `proptest` sequence oracle, plus unified `StreamMatcher` replacing duplicated banner and prompt-ready watchers.
- **Wave 2 (sequential after `config-yaml-and-env-typing`):**
  - [launch-inputs-and-config-seam.md](launch-inputs-and-config-seam.md): unconditional `EffectiveConfig` loading in `src/cli/launch.rs` and two-stage `resolve_launch_inputs` / `build_launch_spec` decomposition in `src/launch/mod.rs`.

```mermaid
flowchart LR
  config["config-yaml-and-env-typing (EnvValueKind, nested config show)"]
  xdg["shared-xdg-and-hook-seams (std XDG, pure hook decisions)"]
  launch["launch-inputs-and-config-seam (unconditional config, LaunchInputs)"]
  pty["pty-and-stream-state-machines (PromptPhase/CancelPhase, StreamMatcher)"]

  config --> launch
```

## Why land before Launch UX

- Launch UX adds nested `launch.*` configuration keys, boolean environment toggles, and `/dev/tty` name-collision prompting across all harnesses; landing `config-yaml-and-env-typing` and `launch-inputs-and-config-seam` first keeps those feature diffs small and avoids duplicating argument parsing.
- Antigravity `SessionStart` title synchronization needs `conversationId` from hook stdin combined with `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` from the environment; `shared-xdg-and-hook-seams` provides that seam without changing current hook behavior.
- Launch startup improvements adjust prompt readiness and cancellation timing in the PTY proxy; `pty-and-stream-state-machines` replaces the fragile nine-flag `tokio::select!` loop with a pure, property-tested transition function before new startup states are added.
