---
state: proposed
needs:
  - multiplexer-capability-contract
touches:
  - plugins/multiplexers/cmux/
  - plugins/multiplexers/tmux/
  - src/launch/mux_title.rs
  - src/launch/mod.rs
  - src/cli/session_title.rs
  - src/hooks/claude/
  - src/hooks/antigravity/
  - plugins/harnesses/opencode/agentelegraph.ts
  - flake.nix
observed-commit: d98b8ae
---

# Bundled cmux and tmux plugins and core extraction

## Observed state

`src/launch/mux_title.rs` hardcodes `ENV_CMUX_SURFACE_ID`, `ENV_TMUX`, `cmux rename-tab`, `cmux rename-workspace`, and `tmux rename-window`, while `plugins/harnesses/opencode/agentelegraph.ts` independently shells out to `cmux` and `tmux` directly.
Broker session registration carries no multiplexer coordinates (`mux`, `workspace`, `group`, `surface`), so peers inspecting active sessions cannot see where a session lives in `cmux` or `tmux`.

## Desired state

- Bundled multiplexer plugins live under `plugins/multiplexers/cmux/` (`agentelegraph-mux-cmux`) and `plugins/multiplexers/tmux/` (`agentelegraph-mux-tmux`) and are packaged in `flake.nix` under `packages.*` and `checks.*` without pulling compiled workspace binaries into `devShells.default`:
  - **`cmux` plugin:** detects `$CMUX_SURFACE_ID` (and queries `cmux` for active workspace, group/pane, surface, and tab title when available), implements `multiplexer/detect` and `multiplexer/set_title` (`cmux rename-tab --surface <id> <title>`, plus `cmux rename-workspace <title>` only when `options.sync_workspace: true`), and optionally exposes `multiplexer/notify` and `multiplexer/status_badge` when supported by `cmux`.
  - **`tmux` plugin:** detects `$TMUX`, queries `tmux display-message -p` for session/workspace, window, pane/surface, and window title in `multiplexer/detect`, and implements `multiplexer/set_title` via `tmux rename-window <title>`.
- `src/launch/mux_title.rs` (or its replacement caller in `src/launch/`) delegates title synchronization and multiplexer detection exclusively to `MultiplexerDispatcher` (`src/plugins/multiplexer.rs`), keeping only the minimal built-in OSC 2 `/dev/tty` fallback in core when no plugin matches.
- Zero hardcoded `cmux` or `tmux` binary names, subcommands, or env-var checks (`CMUX_SURFACE_ID`, `TMUX`) remain in core Rust (`src/launch/`, `src/hooks/`, `src/cli/`, `src/config/`) or in `plugins/harnesses/opencode/agentelegraph.ts`; the OpenCode plugin delegates title sync through `agentelegraph session-title` / plugin dispatch instead of invoking `cmux` or `tmux` directly.
- Session registration hooks and `agentelegraph launch` attach non-empty `multiplexer/detect` fields (`mux`, `mux_workspace`, `mux_group`, `mux_surface`) into session metadata when present so peer queries surface multiplexer coordinates cleanly without core knowing any multiplexer specifics.

## Transition

- Implement the bundled `cmux` and `tmux` multiplexer plugin executables under `plugins/multiplexers/cmux/` and `plugins/multiplexers/tmux/` (speaking the v1 JSON-RPC 2.0 `multiplexer/*` protocol) and wire them as Nix packages in `flake.nix`.
- Replace hardcoded `cmux`/`tmux` dispatch in `src/launch/mux_title.rs` and `src/cli/session_title.rs` with `MultiplexerDispatcher` calls, preserving the built-in OSC 2 `/dev/tty` fallback.
- Remove direct `cmux` and `tmux` `runBestEffortCommand` invocations from `plugins/harnesses/opencode/agentelegraph.ts`, delegating title synchronization through `agentelegraph`.
- Wire best-effort `multiplexer/detect` coordinate attachment into session registration metadata (`src/hooks/claude/`, `src/hooks/antigravity/`, `src/launch/mod.rs`) and add unit and integration tests using fake `cmux`/`tmux` fixtures confirming zero hardcoded multiplexer commands remain in core.
