---
state: proposed
needs:
  - multiplexer-capability-contract
touches:
  - plugins/multiplexers/tmux/
  - src/launch/mux_title.rs
  - src/launch/mod.rs
  - src/cli/harness/session_title.rs
  - src/hooks/claude/
  - src/hooks/antigravity/
  - plugins/opencode/agentelegraph.ts
  - flake.nix
observed-commit: 9c9f6b6
---

# Bundled tmux plugin and core extraction

## Observed state

`src/launch/mux_title.rs` hardcodes `ENV_TMUX`, `ENV_TMUX_PANE`, and `tmux rename-window`, while `plugins/opencode/agentelegraph.ts` independently shells out to `tmux` directly.
Broker session registration carries no live `multiplexer/detect` coordinates (`mux`, `workspace`, `group`, `surface`), so peers inspecting active sessions cannot see rich multiplexer topology beyond `tmux_pane`.

## Desired state

- The bundled multiplexer plugin lives under `plugins/multiplexers/tmux/` (`agentelegraph-mux-tmux`) and is packaged in `flake.nix` under `packages.*` and `checks.*` without pulling compiled workspace binaries into `devShells.default`:
  - **`tmux` plugin:** detects `$TMUX`, queries `tmux display-message -p` for session/workspace, window, pane/surface, and window title in `multiplexer/detect`, and implements `multiplexer/set_title` via `tmux rename-window <title>`.
- `src/launch/mux_title.rs` (or its replacement caller in `src/launch/`) delegates title synchronization and multiplexer detection exclusively to `MultiplexerDispatcher` (`src/plugins/multiplexer.rs`), keeping only the minimal built-in OSC 2 `/dev/tty` fallback in core when no plugin matches.
- Zero hardcoded `tmux` binary names, subcommands, or env-var checks (`TMUX`, `TMUX_PANE`) remain in core Rust (`src/launch/`, `src/hooks/`, `src/cli/`, `src/config/`) or in `plugins/opencode/agentelegraph.ts`; the OpenCode plugin delegates title sync through `agentelegraph session-title` / plugin dispatch instead of invoking `tmux` directly.
- Session registration hooks and `agentelegraph launch` attach non-empty `multiplexer/detect` fields (`mux`, `mux_workspace`, `mux_group`, `mux_surface`) into session metadata when present so peer queries surface multiplexer coordinates cleanly without core knowing any multiplexer specifics.

## Transition

- Implement the bundled `tmux` multiplexer plugin executable under `plugins/multiplexers/tmux/` (speaking the v1 JSON-RPC 2.0 `multiplexer/*` protocol) and wire it as a Nix package in `flake.nix`.
- Replace hardcoded `tmux` dispatch in `src/launch/mux_title.rs` and `src/cli/harness/session_title.rs` with `MultiplexerDispatcher` calls, preserving the built-in OSC 2 `/dev/tty` fallback.
- Remove direct `tmux` `runBestEffortCommand` invocations from `plugins/opencode/agentelegraph.ts`, delegating title synchronization through `agentelegraph`.
- Wire best-effort `multiplexer/detect` coordinate attachment into session registration metadata (`src/hooks/claude/`, `src/hooks/antigravity/`, `src/launch/mod.rs`) and add unit and integration tests using fake `tmux` fixtures confirming zero hardcoded multiplexer commands remain in core.
