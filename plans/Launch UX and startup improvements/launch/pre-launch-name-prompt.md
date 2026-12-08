---
state: implemented
needs:
  - launch-config-and-schema
touches:
  - src/cli/launch.rs
  - src/cli/mod.rs
  - src/launch/mod.rs
  - src/client/mod.rs
observed-commit: 3f9764e
---

# Pre-launch session-name prompt and collision handling

## Observed state

`src/cli/launch.rs` builds a `LaunchSpec` via `build_launch_spec_with_inherited` using `<cwd-basename>` whenever no explicit `--name`/`--session-title` or resume flag is given, without querying `BrokerClient::sessions()` (`GET /sessions`) for existing live sessions.
When a session named `<cwd-basename>` is already active on the broker, `agentelegraph launch` still boots the harness with `/agentelegraph register as "<cwd-basename>"`, causing the broker to reject `register` mid-Turn 1 after paying full startup latency.
Isolated `tmux` experiments verified that opening `/dev/tty` with separate read and write handles preserves `termios` (`ICANON=True`, `ECHO=True`) across `exec` handoff, accepts Enter for the suggested default (`agentelegraph-2`), expands shorthand (`research` -> `agentelegraph: research`), honors `=my-literal` and `other-repo: bugfix` verbatim, and fails immediately with `ENXIO` (`errno=6`) in detached non-TTY sessions without hanging.

## Desired state

- Before constructing `LaunchSpec`, `agentelegraph launch` evaluates whether pre-launch prompting is eligible:
  - Skip prompting unconditionally when `--name`/`--session-title` (or Claude's `--name` in `extra_args`) was explicitly supplied, `AGENTELEGRAPH_LAUNCH_NAME` was inherited on wrapper re-entry, a resume flag (`--continue`, `--resume`, `-c`, `-r`) is present, `--dry-run` is set, or the effective policy is `never` (`--no-prompt-name` or `launch.prompt_name: never`).
  - When effective policy is `on-collision` (default) or `always` (`--prompt-name` or `launch.prompt_name: always`), query `GET /sessions` using `BrokerClient` with a short bounded timeout (reusing `healthz_timeout_ms`, default 300 ms).
  - If the broker is unreachable and `--check-broker` was not set, degrade gracefully without blocking launch: skip collision detection in `on-collision` mode, or still prompt with `<cwd-basename>` in `always` mode.
- Collision detection checks active (non-stale) sessions returned by `GET /sessions` against `<cwd-basename>` and computes the first unused auto-incremented fallback (`<cwd-basename>-2`, `<cwd-basename>-3`, ...).
- When prompting, `agentelegraph launch` opens `/dev/tty` directly (never `stdin`/`stdout`):
  - If `/dev/tty` cannot be opened (`ENXIO` or non-interactive environment), skip the prompt cleanly and use the collision-free auto-incremented default (emitting a single stderr notice on collision) so headless scripts and tests never hang.
  - Print a concise collision notice (when colliding) followed by `Session name [<default>]: ` to `/dev/tty`, flush, and read one line.
  - Pressing Enter (empty input) or EOF (`Ctrl-D`) accepts `<default>`; `Ctrl-C` aborts launch cleanly with a non-zero exit code without spawning the harness.
- **Input formatting decision (recommended default: shorthand expansion with explicit escape):**

  | User input | `name_shorthand: true` (recommended) | `name_shorthand: false` |
  | --- | --- | --- |
  | `""` (Enter) | `<default>` (e.g. `agentelegraph-2`) | `<default>` |
  | `research` | `<cwd-basename>: research` | `research` |
  | `other-repo: bugfix` | `other-repo: bugfix` (contains `:`) | `other-repo: bugfix` |
  | `agentelegraph-plan` | `agentelegraph-plan` (starts with `<cwd-basename>`) | `agentelegraph-plan` |
  | `=custom-name` | `custom-name` (explicit literal escape) | `=custom-name` |

  - Expanding bare topic words to `<cwd-basename>: <input>` matches existing multi-session peer conventions while keeping full names (`:`), repo-prefixed names, `=<literal>` escapes, and explicit `--session-title` flags completely literal.
- The resolved name flows identically into `AGENTELEGRAPH_LAUNCH_NAME` and `LaunchSpec` across all four harnesses (`agy`, `claude`, `codex`, and `opencode`), using `NameSource::Explicit` when the user confirmed or edited a name so the Turn 1 prompt reflects the chosen identity.

## Transition

- Add pure helper functions in `src/launch/mod.rs` for collision detection (`next_available_session_name`), prompt input formatting (`format_prompted_session_name`), and prompt eligibility resolution (`PromptDecision`).
- Add a small Unix `/dev/tty` prompt helper in `src/launch/mod.rs` (with a `BufRead`/`Write` injectable core for deterministic unit tests and clean `ENXIO` fallback on non-TTY environments).
- Wire `BrokerClient::sessions()` lookup and pre-launch prompting into `src/cli/launch.rs` before `build_launch_spec_with_inherited` and before `run_pty_launch` / `exec_launch`.
- Add unit tests for auto-incremented collision resolution (`repo`, `repo-2`, `repo-3`), shorthand expansion and `=` escape, `on-collision` / `always` / `never` policy matrices, `--prompt-name` / `--no-prompt-name` overrides, resume/explicit/dry-run skip rules, and unreachable-broker degradation.
