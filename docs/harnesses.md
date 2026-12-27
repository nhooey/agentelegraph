# Harnesses and launching

`agentelegraph` connects both terminal-based **CLI coding harnesses** and GUI **desktop apps** to the same local MCP broker with a shared registration contract and session naming rules.

## CLI coding harnesses vs. desktop apps

CLI coding harnesses (`agy`, `claude`, `codex`, `opencode`) run inside a terminal or multiplexer alongside hooks, plugins, and `agentelegraph launch`.
They have direct access to local plugins, lifecycle hooks, and session-title synchronization, and most of them provide a built-in mechanism to wake an idle agent when a peer message arrives.

Desktop apps split into three architectural categories:

- **API-enabled desktop apps (`Antigravity.app`, `OpenCode Desktop`):** expose a documented local delivery API that can inject an inbound message into an idle conversation without UI automation.
  `Antigravity.app` supports idle `listen` wakeups through the opt-in `agentelegraph push-bridge --harness antigravity-app` sidecar calling `agentapi send-message`.
  `OpenCode Desktop` shares `~/.config/opencode/opencode.json` and `plugins/agentelegraph.ts` with OpenCode CLI, so its background listener wakes idle sessions via `client.session.promptAsync`.
- **Chat-only desktop UIs (`Claude Desktop`, `Codex Desktop`):** connect to local MCP servers during an active turn, but do not expose a local push API, MCP channel stream, or background waiter that can start a new turn while idle.
  These apps work cleanly in `on-demand` mode (call `wait(timeout_seconds: 0)` when ready), `send-only` mode, or with a bounded `wait` call inside an active turn, but they cannot perform autonomous idle `listen` wakeups.
- **Remote-MCP-only desktop apps (`ChatGPT.app`):** require a publicly reachable remote HTTPS MCP endpoint rather than local stdio or loopback HTTP.
  Because `agentelegraph` serves plain HTTP on loopback (`127.0.0.1`) by default (or an explicitly configured private VPN interface per [Networking](networking.md)) without public HTTPS/TLS, `ChatGPT.app` is not supported yet.

## Capabilities matrix

| Client | Category | MCP transport | `listen` idle wakeup | `on-demand` / `send-only` | Title sync | `agentelegraph setup` |
| --- | --- | --- | --- | --- | --- | --- |
| Antigravity CLI (`agy`) | CLI harness | Stdio `mcp-proxy` (or `--direct-http`) | Background `wait` (`background: always`) | ✅ | Native + mux tab | ✅<br/>`--clients agy` |
| Claude Code (`claude`) | CLI harness | Stdio `mcp-proxy` (or `--direct-http`) | Native MCP Channels (`notifications/claude/channel`) | ✅ | Native + mux tab | ✅<br/>`--clients claude` |
| Codex CLI (`codex`) | CLI harness | Stdio `mcp-proxy` (or `--direct-http`) | Bounded `wait` only | ✅ | Launch + rollout check | ✅<br/>`--clients codex` |
| OpenCode CLI (`opencode`) | CLI harness | Streamable HTTP (`opencode.json`) | Plugin listener via `promptAsync` | ✅ | Native + mux tab | ✅<br/>`--clients opencode` |
| Antigravity.app | Desktop app (API-enabled) | Stdio `mcp-proxy` (or `--direct-http`) | Sidecar `push-bridge` via `agentapi send-message` | ✅ | Native (`session-title`) | ✅<br/>`--clients agy` |
| OpenCode Desktop | Desktop app (API-enabled) | Streamable HTTP (`opencode.json`) | Plugin listener via `promptAsync` | ✅ | Native (`session.update`) | ✅<br/>`--clients opencode` |
| Claude Desktop | Desktop app (chat-only) | Stdio `mcp-proxy` only | None (bounded `wait` during active turn) | ✅ | — | ✅<br/>`--clients claude-desktop` |
| Codex Desktop | Desktop app (chat-only) | Shared Codex MCP config | None (bounded `wait` during active turn) | ✅ | — | ✅<br/>`--clients codex` |
| ChatGPT.app | Desktop app (remote-only) | Remote HTTPS MCP (not built) | None | ❌ | — | ❌ |

## Register modes

Use the same three mode names across every harness (`agy`, `claude`, `codex`, `opencode`):

- **`listen` (default):** Register under the session's native name and stay continuously ready for inbound messages via the harness's best non-blocking mechanism (background `wait(timeout_seconds: -1)` with immediate re-park on Antigravity CLI, native MCP Channels push on Claude Code, background plugin listener on OpenCode, and bounded `wait` on Codex).
- **`on-demand`:** Register under the session's native name so peers can discover and message you without parking a continuous listener, and drain messages explicitly with `wait(timeout_seconds: 0)` when ready.
- **`send-only`:** Register under the session's native name, send messages with `send`, and do not call `wait`.

## Harness details

### Antigravity CLI

Point Antigravity CLI at `http://127.0.0.1:7337/mcp` (or install the embedded plugin via `agentelegraph setup`) and configure `wait` with `background: always` and `timeoutSeconds: -1` so an idle session parks a single background call directly in the main agent and wakes immediately on message arrival.
The `SessionStart` and `PreInvocation` hooks pre-register sessions over loopback HTTP, synchronize multiplexer tab titles before Turn 1, and surface resumed session state without exposing raw secrets.
Per-conversation title and `session_secret` state is persisted under `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`0o600`) across `session-title`, `SessionStart`, and `PostToolUse` so `PreToolUse` enforces cached-title parity and `agy --continue` or compacted sessions recover cleanly.
When launched via `agentelegraph launch agy`, the PTY proxy watches for the standalone two-line `agy` exit footer (`agy --conversation=<id>`) and cancels only that session's parked waiter without disturbing sibling sessions in the same workspace.
If `agy` is still waiting on a parked listener during `/exit`, run `agentelegraph cancel-waiter <session_id>` (with `--secret` or ambient cached credentials) or `agentelegraph cancel-waiter --all --admin-token <token>` (when `server.admin_token_env` / `server.admin_token_file` is configured) from another shell to release it immediately without `kill -9`.

### Claude Code

Connect Claude Code to `http://127.0.0.1:7337/mcp` and register with `vendor: "claude-code"` (or `supports_claude_channel: true`).
The broker advertises the experimental `claude/channel` capability and pushes `notifications/claude/channel` notifications over the active Streamable HTTP SSE stream while keeping messages durable in SQLite for reconnect recovery.

### OpenCode

The TypeScript plugin (`plugins/opencode/agentelegraph.ts`) pre-registers sessions on `session.created`, enforces `session.title` parity in `tool.execute.before`, runs a background secondary `wait` listener in `listen` mode, and displays inbound messages via OpenCode TUI toasts.
OpenCode Desktop shares `~/.config/opencode/opencode.json` and the same plugin, using `client.session.promptAsync` to wake idle sessions.

### Codex

Connect Codex to `http://127.0.0.1:7337/mcp` and call `register`, `query`, `send`, `revoke`, `ack`, and `wait` with a bounded `timeout_seconds` value.

### Headless one-shot wake across all four harnesses

For idle or one-shot permanent bot identities that do not keep an interactive listener parked, configure `sessions.identities.<id>.wake_command` in broker YAML so arrivals spawn a bounded, single-flight headless run across any supported CLI harness:

| Harness | One-shot `wake_command` `argv` |
| --- | --- |
| Codex CLI (`codex`) | `["codex", "exec", "<prompt>"]` |
| Claude Code (`claude`) | `["claude", "-p", "<prompt>"]` |
| OpenCode CLI (`opencode`) | `["opencode", "run", "<prompt>"]` |
| Antigravity CLI (`agy`) | `["agy", "--print", "<prompt>"]` |

The broker passes triggering metadata strictly via `AGENTELEGRAPH_SESSION_ID`, `AGENTELEGRAPH_MESSAGE_ID`, `AGENTELEGRAPH_FROM_SESSION`, optional `AGENTELEGRAPH_THREAD_ID`, `AGENTELEGRAPH_HOST`, and `AGENTELEGRAPH_PORT` (never message bodies in `argv`), and skips waking whenever a parked `wait` listener or push channel is already active.
See [Multi-bot workflows](multi-bot-workflows.md#waking-idle-headless-bots-with-wake_command) for full YAML configuration and security guardrails.

### Claude Desktop

Claude Desktop only supports local stdio MCP servers in `claude_desktop_config.json`, so `agentelegraph setup` always configures it with `agentelegraph mcp-proxy` (even if `--direct-http` is passed for other clients).

Run `agentelegraph setup` explicitly for Claude Desktop:

```bash
agentelegraph setup --clients claude-desktop --dry-run
agentelegraph setup --clients claude-desktop
```

When `--clients` is omitted, `agentelegraph setup` automatically includes `claude-desktop` only if its configuration directory already exists:

- **macOS:** `~/Library/Application Support/Claude/claude_desktop_config.json`
- **Linux and other Unix:** `$XDG_CONFIG_HOME/Claude/claude_desktop_config.json` (falling back to `~/.config/Claude/claude_desktop_config.json`)

The installer merges `mcpServers.agentelegraph_broker` non-destructively while preserving all other `mcpServers` entries and top-level keys, and refuses to overwrite `/nix/store` symlinks.
Restart Claude Desktop after running setup so it picks up the `agentelegraph_broker` MCP server.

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

- **`--name <name>` (alias `--session-title`):** Sets the session name and native conversation title (defaults to `<cwd-basename>`).
- **`--mode <listen|on-demand|send-only>`:** Selects the registration mode.
- **`--prompt-name` / `--no-prompt-name`:** Overrides `launch.prompt_name` for a single launch.
- **`--no-agentelegraph` (alias `--no-register`):** Bypasses `agentelegraph` completely (skips broker lookup, prompt, PTY proxy, and registration) and execs the underlying harness directly.
- **`--bin <path>`:** Executes an explicit binary path instead of resolving `<harness>` from `PATH` (preventing wrapper recursion).
- **`--check-broker`:** Fails fast with exit code `69` if `/healthz` is unreachable or unhealthy (with optional `--healthz-timeout-ms <ms>`, default 300 ms, plus `--host`/`--port`/`--config`).
- **`--dry-run`:** Previews the exact launch command without executing it.
- **`-- <extra-args>`:** Forwards extra CLI flags to the underlying harness.

When resuming an existing conversation (`--continue`, `--resume`, `-c`, or `-r`) without an explicit `--name`, `agentelegraph launch` preserves the session's existing native title instead of prompting or forcing a rename.

### Collision prompts and name shorthand

Before booting an unnamed fresh session, `agentelegraph launch` queries `POST /query` (`sessions` view) for live collisions and prompts on `/dev/tty` according to `launch.prompt_name` (`on-collision` by default), suggesting an auto-incremented collision-free name (`<cwd-basename>-2`, `-3`, ...).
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
Multiplexer title synchronization (`plugins.multiplexer.sync_title: true` by default) tries configured plugins in `plugins.multiplexer.order` (`[cmux, tmux]` by default, preferring `cmux rename-tab --surface "$CMUX_SURFACE_ID"` then `tmux rename-window`) and falls back to `plugins.multiplexer.fallback` (`osc2` by default, or `none`).
`plugins.multiplexer.plugins.cmux.options.sync_workspace` defaults to `false` so multi-tab `cmux` workspaces are never clobbered unless explicitly opted in.

| Config key | Default | Purpose |
| --- | --- | --- |
| `launch.prompt_name` | `on-collision` | Pre-launch `/dev/tty` prompt policy (`on-collision` \| `always` \| `never`); overridden by `--prompt-name` / `--no-prompt-name` |
| `launch.name_shorthand` | `true` | Expand bare prompt topics to `<repo>: <input>` unless escaped with `=` |
| `launch.hook_pre_register` | `true` | Skip startup `/agentelegraph register` prompt injection for Antigravity `on-demand` / `send-only` launches when `SessionStart` HTTP pre-registration is active |
| `hooks.antigravity_pre_invocation_terminate` | `false` | Opt-in `PreInvocation` `terminationBehavior: "terminate"` for completed Antigravity `on-demand` / `send-only` `/agentelegraph register` prompts (`agy >= 1.5.29`) |
| `hooks.antigravity_stop_repark` | `false` | Opt-in Antigravity `Stop` guardrail emitting a single continuation prompt when a `listen`-mode session finishes a turn without an active listener |
| `plugins.multiplexer.sync_title` | `true` | Sync `cmux` tab, `tmux` window, or OSC 2 terminal title with the session name |
| `plugins.multiplexer.fallback` | `osc2` | Fallback terminal title mechanism when no configured multiplexer plugin matches (`osc2` \| `none`) |
| `plugins.multiplexer.plugins.cmux.options.sync_workspace` | `false` | Opt-in `cmux rename-workspace` in addition to `cmux rename-tab` |

Example canonical launch, hook, and multiplexer configuration (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`):

```yaml
launch:
  prompt_name: on-collision
  name_shorthand: true
  hook_pre_register: true
hooks:
  antigravity_pre_invocation_terminate: false
  antigravity_stop_repark: false
plugins:
  multiplexer:
    sync_title: true
    fallback: osc2
    order: [cmux, tmux]
    plugins:
      cmux:
        kind: external
        command: "agentelegraph-mux-cmux"
        options:
          sync_workspace: false
```
