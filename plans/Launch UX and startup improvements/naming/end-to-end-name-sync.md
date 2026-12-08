---
state: implemented
needs:
  - launch-config-and-schema
  - pre-launch-name-prompt
touches:
  - src/launch/mod.rs
  - src/cli/launch.rs
  - src/cli/session_title.rs
  - src/hooks/antigravity.rs
  - src/hooks/claude.rs
  - plugins/opencode/agentelegraph.ts
observed-commit: 3f9764e
---

# End-to-end session name synchronization

## Observed state

Session naming currently synchronizes only two of the three visible layers: the broker `session_id` and the harness native conversation title (`claude --name`, OpenCode `session.update`, or `agentelegraph session-title` in Antigravity).
Multiplexer and terminal titles (`cmux` tab titles, `tmux` window titles, and terminal OSC 2 titles) are never updated by `agentelegraph launch`, `agentelegraph session-title --set`, or registration hooks, so terminal tabs drift from the active broker `session_id` and conversation title.
When a user renames a session mid-flight via `/rename <new-name>` and re-runs `/agentelegraph register` (or runs `agentelegraph session-title --set <new-name>`), only the conversation title and broker registration update while the `cmux` tab or `tmux` window keeps the stale launch title.

## Desired state

- Every named session stays synchronized across all three layers ("names for all things") from a single resolved title:

  | Layer | Mechanism | Sync trigger |
  | --- | --- | --- |
  | Broker `session_id` | `register(session_id: "<name>")` with `PreToolUse` parity enforcement | Initial `/agentelegraph register` and post-`/rename` re-register |
  | Harness native title | `agy`: `SessionStart` hook (`UpdateConversation` when env present) or `session-title` fallback; `claude`: `--name <name>`; `opencode`: `session.update({ body: { title } })`; `codex`: rollout title check via `codex-check-session` | Launch (`agentelegraph launch`), `SessionStart`, and `/rename` |
  | Multiplexer / terminal tab title | `cmux` (`$CMUX_SURFACE_ID` set): `cmux rename-tab --surface "$CMUX_SURFACE_ID" <name>` (plus optional `cmux rename-workspace` only when `launch.sync_cmux_workspace: true`); `tmux` (`$TMUX` set, no `$CMUX_SURFACE_ID`): `tmux rename-window <name>`; standalone TTY fallback: OSC 2 (`\x1b]2;<name>\x07`) written to `/dev/tty` | Pre-exec in `agentelegraph launch`, `agentelegraph session-title --set`/`--ensure`, and post-register / `SessionStart` hooks |

- Multiplexer title synchronization is governed by `launch.sync_mux_title` (default `true`) and is strictly best-effort: missing `cmux`/`tmux` binaries, non-TTY environments, or IPC failures never abort launch, hooks, or `session-title`.
- `cmux` workspace titles are preserved by default (`launch.sync_cmux_workspace: false`) so launching a tab inside a multi-tab workspace never overwrites the workspace title unless explicitly opted in.
- Re-sync on `/rename`:
  - Running `agentelegraph session-title --set <new-name>` (or `--ensure` when it updates an unset title) also invokes the multiplexer title sync helper.
  - Claude Code `PostToolUse` (`claude-post-register`), OpenCode `tool.execute.after` (`register`), and Antigravity `PreToolUse`/`SessionStart` hooks sync the multiplexer tab title to the newly registered `session_id` so `/rename` followed by `/agentelegraph register` keeps all three layers aligned automatically.
- `tmux rename-window` was verified in an isolated `tmux` server (`tmux rename-window -t <target> "agentelegraph: launch-ux"` -> `#W` updated immediately), and `cmux --help` confirmed `cmux rename-tab [--surface <id\|ref\|index>] <title>` as the tab-scoped command distinct from `cmux rename-workspace`.

## Transition

- Add a focused, pure-dispatch multiplexer title sync module (e.g. `src/launch/mux_title.rs` exported from `src/launch/mod.rs`) that detects `$CMUX_SURFACE_ID`, `$TMUX`, or `/dev/tty` in priority order and builds/executes the corresponding command or OSC 2 write when `sync_mux_title` is enabled.
- Invoke multiplexer title sync in `src/cli/launch.rs` once the final session name is resolved (skipped on `--dry-run` or resumed unnamed sessions until registration resolves the title).
- Invoke multiplexer title sync from `src/cli/session_title.rs` after a title update, from `src/hooks/claude.rs` (`claude-post-register`), from `src/hooks/antigravity.rs` (`antigravity-session-start` and `antigravity-pre-register`), and from `plugins/opencode/agentelegraph.ts` after `register`.
- Add unit tests covering environment precedence (`CMUX_SURFACE_ID` over `TMUX` over OSC 2), `sync_mux_title: false` no-op, `sync_cmux_workspace: false` safety (never invoking `rename-workspace`), and best-effort error ignoring.
