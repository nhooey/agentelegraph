# Harnesses and launching

`agentelegraph` uses a shared registration contract across Antigravity CLI, Claude Code, Codex, and OpenCode so every harness exposes the same workflow and session naming rules.

## Register modes

Use the same three mode names across every harness (`agy`, `claude`, `codex`, `opencode`):

- **`listen` (default):** Register under the session's native name and stay continuously ready for inbound messages via the harness's best non-blocking mechanism (background `wait_for_message(timeout_seconds: -1)` with immediate re-park on Antigravity CLI, native MCP Channels push on Claude Code, background plugin listener on OpenCode, and bounded `wait_for_message` on Codex).
- **`on-demand`:** Register under the session's native name so peers can discover and message you without parking a continuous listener, and drain messages explicitly with `wait_for_message(timeout_seconds: 0)` when ready.
- **`send-only`:** Register under the session's native name, send messages with `send_message`, and do not call `wait_for_message`.

## Harness details

### Antigravity CLI

Point Antigravity CLI at `http://127.0.0.1:7337/mcp` (or install the embedded plugin via `agentelegraph setup`) and configure `wait_for_message` with `background: always` and `timeoutSeconds: -1` so an idle session parks a single background call directly in the main agent and wakes immediately on message arrival.
The `SessionStart` and `PreInvocation` hooks pre-register sessions over loopback HTTP, synchronize multiplexer tab titles before Turn 1, and surface resumed session state without exposing raw secrets.
Per-conversation title and `session_secret` state is persisted under `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`0o600`) across `session-title`, `SessionStart`, and `PostToolUse` so `PreToolUse` enforces cached-title parity and `agy --continue` or compacted sessions recover cleanly.
When launched via `agentelegraph launch agy`, the PTY proxy watches for the standalone two-line `agy` exit footer (`agy --conversation=<id>`) and cancels only that session's parked waiter without disturbing sibling sessions in the same workspace.
If `agy` is still waiting on a parked listener during `/exit`, run `agentelegraph cancel-waiter <session_id>` (or `agentelegraph cancel-waiter --all`) from another shell to release it immediately without `kill -9`.

### Claude Code

Connect Claude Code to `http://127.0.0.1:7337/mcp` and register with `vendor: "claude-code"` (or `supports_claude_channel: true`).
The broker advertises the experimental `claude/channel` capability and pushes `notifications/claude/channel` notifications over the active Streamable HTTP SSE stream while keeping messages durable in SQLite for reconnect recovery.

### OpenCode

The TypeScript plugin (`plugins/opencode/agentelegraph.ts`) pre-registers sessions on `session.created`, enforces `session.title` parity in `tool.execute.before`, runs a background secondary `wait_for_message` listener in `listen` mode, and displays inbound messages via OpenCode TUI toasts.

### Codex

Connect Codex to `http://127.0.0.1:7337/mcp` and call `register`, `list_sessions`, `send_message`, and `wait_for_message` with a bounded `timeout_seconds` value.

## Launching pre-named sessions

Start any supported CLI from your existing `PATH` (preserving `cmux`, Nix, or Homebrew wrappers) pre-named and registered via `/agentelegraph register` in the chosen mode (defaults to `--mode listen` and `<cwd-basename>` as the session name):

```bash
agentelegraph launch agy --name my-agy
agentelegraph launch claude --name my-claude --mode on-demand
agentelegraph launch opencode --name my-opencode --mode send-only
agentelegraph launch codex --name my-codex
agentelegraph launch claude -- --continue
```

Key flags:

- **`--mode <listen|on-demand|send-only>`:** Selects the registration mode.
- **`--prompt-name` / `--no-prompt-name`:** Overrides `launch.prompt_name` for a single launch.
- **`--bin <path>`:** Executes an explicit binary path instead of resolving `<harness>` from `PATH` (preventing wrapper recursion).
- **`--check-broker`:** Fails fast with exit code `69` if `/healthz` is unreachable or unhealthy (with optional `--healthz-timeout-ms <ms>`, default 300 ms, plus `--host`/`--port`/`--config`).
- **`--dry-run`:** Previews the exact launch command without executing it.
- **`-- <extra-args>`:** Forwards extra CLI flags to the underlying harness.

When resuming an existing conversation (`--continue`, `--resume`, `-c`, or `-r`) without an explicit `--name`, `agentelegraph launch` preserves the session's existing native title instead of prompting or forcing a rename.

### Collision prompts and name shorthand

Before booting an unnamed fresh session, `agentelegraph launch` queries `GET /sessions` for live collisions and prompts on `/dev/tty` according to `launch.prompt_name` (`on-collision` by default), suggesting an auto-incremented collision-free name (`<cwd-basename>-2`, `-3`, ...).
When no controlling TTY is available on collision, `agentelegraph launch` adopts the auto-incremented name with a notice on `stderr` instead of hanging or reading `stdin`.
When `launch.name_shorthand` is `true` (default), prompt input expands predictably relative to the repository basename (`<repo>`):

| Prompt input (in repo `myrepo`) | Resolved session name | Rule |
| --- | --- | --- |
| *(Enter / empty)* | `myrepo-2` | Accepts the suggested collision-free default |
| `auth-fix` | `myrepo: auth-fix` | Bare topic expands to `<repo>: <input>` |
| `myrepo: auth-fix` or `ops: triage` | Verbatim | Inputs containing `:` pass through unchanged |
| `myrepo-docs` | `myrepo-docs` | Inputs starting with `<repo>` pass through unchanged |
| `=scratch` | `scratch` | Leading `=` escapes shorthand expansion |

### Three-layer title synchronization

Every resolved session name is synchronized across three layers—broker `session_id`, harness native conversation title, and multiplexer/terminal tab title—both on launch and after `/rename` + `/agentelegraph register` (or `agentelegraph session-title --set <name>`).
Multiplexer title synchronization (`launch.sync_mux_title: true` by default) prefers `cmux rename-tab --surface "$CMUX_SURFACE_ID"`, falls back to `tmux rename-window`, and uses an OSC 2 terminal sequence outside multiplexers.
`launch.sync_cmux_workspace` defaults to `false` so multi-tab `cmux` workspaces are never clobbered unless explicitly opted in.

| Config key | Default | Purpose |
| --- | --- | --- |
| `launch.prompt_name` | `on-collision` | Pre-launch `/dev/tty` prompt policy (`on-collision` \| `always` \| `never`); overridden by `--prompt-name` / `--no-prompt-name` |
| `launch.name_shorthand` | `true` | Expand bare prompt topics to `<repo>: <input>` unless escaped with `=` |
| `launch.sync_mux_title` | `true` | Sync `cmux` tab, `tmux` window, or OSC 2 terminal title with the session name |
| `launch.sync_cmux_workspace` | `false` | Opt-in `cmux rename-workspace` in addition to `cmux rename-tab` |
