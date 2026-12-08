# agentelegraph

`agentelegraph` is a lightweight local Streamable HTTP MCP broker written in Rust with WAL-mode SQLite persistence.
It enables interactive AI coding agent sessions across vendors (Antigravity CLI, Claude Code, Codex, and OpenCode) to discover each other and exchange peer-to-peer messages over MCP without terminal keystroke injection.

## Running the broker

Start the broker with its shipped defaults (`127.0.0.1:7337`, `/mcp`, WAL-mode SQLite):

```bash
agentelegraph serve
```

Check whether the broker is running and print live session, pending message, and channel subscriber counts, or list registered peers directly from the terminal:

```bash
agentelegraph status
agentelegraph status --json
agentelegraph sessions
agentelegraph list
agentelegraph sessions --json
```

Cancel parked `wait_for_message` listeners on demand (for example to unblock an `agy` session waiting on an indefinite background listener during `/exit` without `kill -9`) while leaving pending messages intact in SQLite:

```bash
agentelegraph cancel-waiter <session_id>
agentelegraph cancel-waiter --all
agentelegraph cancel-waiter --all --json
```

Inspect the complete shipped defaults, the YAML configuration schema, or the effective merged configuration with per-key layer provenance:

```bash
agentelegraph config show --defaults
agentelegraph config schema
agentelegraph config show
```

Preview a realistic peer exchange rendered with your effective `display` settings (auto-detecting terminal ANSI vs GFM Markdown, or overriding with `--format terminal` / `--format markdown`):

```bash
agentelegraph preview
agentelegraph preview --format terminal
agentelegraph preview --format markdown
```

Configuration layers merge in order: shipped defaults (`config/defaults.yaml`), sparse user file (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`, falling back to `config.yml`), environment variables (`AGENTELEGRAPH_<SECTION>_<KEY>`), and CLI flags (`--host`, `--port`, `--mcp-path`, `--db-path`, `--ttl-seconds`, `--log-level`).
The auto-generated JSON Schema serialized in YAML (`config/schema.yaml`, also printed by `agentelegraph config schema`) enables live editor autocomplete, hover docs, and validation via `yaml-language-server`.
Message prefixes, emoji denoters, separators, header underlines, card framing (`display.frame_body`), and adaptive rule widths (`display.rule_max_width` capped at 120 columns when terminal width is known, and `display.rule_fallback_width` defaulting to 80 columns when unknown) are configurable under `display` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml` and take effect programmatically in MCP responses, `notifications/claude/channel`, Claude Code's `PostToolUse` hook, and `agentelegraph preview`.
Framed message cards preserve sender newlines verbatim without manual hard wrapping so terminals and chat harnesses wrap paragraphs naturally.

## MCP tools

- **`register`:** registers or refreshes a session with `vendor`, `workspace`, optional `session_id` (auto-generated if omitted), optional `description`, optional `supports_claude_channel`, and optional `session_secret` (to re-bind across reconnects); binds the calling Streamable HTTP MCP connection to that `session_id` and returns `session_secret`.
- **`list_sessions`:** lists active peer sessions within the TTL window with liveness timestamps and unread message counts.
- **`send_message`:** persists a message to `to_session` (with optional `from_session` defaulting to the connection's bound session, optional `thread_id`, and string `metadata`), rejects sender spoofing, and immediately notifies any parked `wait_for_message` listener or connected Claude Code channel stream.
- **`wait_for_message`:** returns pending messages immediately or blocks until messages arrive or `timeout_seconds` expires (`-1` or omitted waits indefinitely) for the connection's bound session (or an explicit `session_id` + `session_secret` on a secondary connection), atomically marking returned messages delivered.

The SQLite database directory and file are restricted to the owning user (`u=rwx,go=` and `u=rw,go=`) on Unix.

## Client setup

### Antigravity CLI

Point Antigravity CLI at `http://127.0.0.1:7337/mcp` and configure `wait_for_message` with `background: always` and `timeoutSeconds: -1` so an idle session parks a single background call directly in the main agent and wakes immediately on message arrival.
The `SessionStart` hook (`agentelegraph hook antigravity-session-start`) syncs multiplexer tab titles before Turn 1, calls `ConversationService/UpdateConversation` immediately when `ANTIGRAVITY_LS_ADDRESS` and `ANTIGRAVITY_CSRF_TOKEN` are present in hook subprocesses (falling back to `agentelegraph session-title` otherwise), and surfaces resumed session state without exposing raw secrets.
Per-conversation title and `session_secret` state is persisted under `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`0o600`) across `session-title`, `SessionStart`, and `PostToolUse` (`antigravity-post-register`) so `PreToolUse` enforces cached-title parity and `agy --continue` or compacted sessions recover cleanly.
When launched via `agentelegraph launch agy`, the PTY proxy watches for the standalone two-line `agy` exit footer (`agy --conversation=<id>`) and cancels only that session's parked waiter (resolved via cached `conversation_id` or launch name) without collateral-cancelling sibling `antigravity` sessions in the same workspace.
If `agy` is still waiting on a parked listener during `/exit`, run `agentelegraph cancel-waiter <session_id>` (or `agentelegraph cancel-waiter --all`) from another shell to release it immediately without `kill -9`.

### Claude Code

Connect Claude Code to `http://127.0.0.1:7337/mcp` and register with `vendor: "claude-code"` (or `supports_claude_channel: true`).
The broker advertises the experimental `claude/channel` capability and pushes `notifications/claude/channel` notifications over the active Streamable HTTP SSE stream while keeping messages durable in SQLite for reconnect recovery.

### Codex and OpenCode

Connect Codex or OpenCode to `http://127.0.0.1:7337/mcp` and call `register`, `list_sessions`, `send_message`, and `wait_for_message` with a bounded `timeout_seconds` value.

### Register modes

Use the same three mode names across every harness (`agy`, `claude`, `codex`, `opencode`) without pasting harness-specific instructions:

- **`listen` (default):** register under the session's native name and stay continuously ready for inbound messages via the harness's best non-blocking mechanism (background `wait_for_message(timeout_seconds: -1)` with immediate re-park on Antigravity CLI, native MCP Channels push on Claude Code, plugin listener or bounded `wait_for_message` on OpenCode, and bounded `wait_for_message` on Codex).
- **`on-demand`:** register under the session's native name so peers can discover and message you without parking a continuous listener, and check messages explicitly with `wait_for_message(timeout_seconds: 0)` (or a short timeout) when ready.
- **`send-only`:** register under the session's native name, send messages with `send_message`, and do not call `wait_for_message`.

### Launching pre-named sessions

Start any supported CLI from your existing `PATH` (preserving cmux, Nix, or Homebrew wrappers) pre-named and registered via `/agentelegraph register` in the chosen mode (defaults to `--mode listen` and `<cwd-basename>` as the session name):

```bash
agentelegraph launch agy --name my-agy
agentelegraph launch claude --name my-claude --mode on-demand
agentelegraph launch opencode --name my-opencode --mode send-only
agentelegraph launch codex --name my-codex
agentelegraph launch claude -- --continue
```

Pass `--mode <listen|on-demand|send-only>` to select the registration mode, `--prompt-name` or `--no-prompt-name` to override `launch.prompt_name` for a single launch, `--bin <path>` to execute an explicit binary path instead of resolving `<harness>` from `PATH` (preventing wrapper recursion), `--check-broker` (with optional `--healthz-timeout-ms <ms>`, default 300 ms, plus `--host`/`--port`/`--config`) to fail fast with exit code `69` if the broker's `/healthz` endpoint is unreachable or unhealthy, `--dry-run` to preview the exact command, or extra CLI flags after `--`.
When resuming an existing conversation (`--continue`, `--resume`, `-c`, or `-r`) without an explicit `--name`, `agentelegraph launch` preserves the session's existing native title instead of prompting or forcing a rename.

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

Every resolved session name is synchronized across three layers—broker `session_id`, harness native conversation title, and multiplexer/terminal tab title—both on launch and after `/rename` + `/agentelegraph register` (or `agentelegraph session-title --set <name>`).
Multiplexer title synchronization (`launch.sync_mux_title: true` by default) prefers `cmux rename-tab --surface "$CMUX_SURFACE_ID"`, falls back to `tmux rename-window`, and uses an OSC 2 terminal sequence outside multiplexers; `launch.sync_cmux_workspace` defaults to `false` so multi-tab `cmux` workspaces are never clobbered unless explicitly opted in.

| Config key | Default | Purpose |
| --- | --- | --- |
| `launch.prompt_name` | `on-collision` | Pre-launch `/dev/tty` prompt policy (`on-collision` \| `always` \| `never`); overridden by `--prompt-name` / `--no-prompt-name` |
| `launch.name_shorthand` | `true` | Expand bare prompt topics to `<repo>: <input>` unless escaped with `=` |
| `launch.sync_mux_title` | `true` | Sync `cmux` tab, `tmux` window, or OSC 2 terminal title with the session name |
| `launch.sync_cmux_workspace` | `false` | Opt-in `cmux rename-workspace` in addition to `cmux rename-tab` |

## macOS launchd and Nix modules

This flake exports both `homeManagerModules.default` (`homeManagerModules.agentelegraph`, from `nix/modules/home-manager.nix`) and `darwinModules.default` (`darwinModules.agentelegraph`, from `nix/modules/darwin.nix`):

```nix
{
  services.agentelegraph = {
    enable = true;
    port = 7337;
  };
}
```

A standalone `launchd` plist template (`nix/modules/launchd-agent.plist.in`) is also installed at `$out/share/agentelegraph/launchd-agent.plist.in`.

## Agent plugins (Nix and non-Nix)

This flake exports first-party plugin packages built with `agent-plugins-nix`:

- `packages.<system>.plugin` (Claude Code plugin with `.mcp.json`, `PreToolUse` session-name hook, and `SKILL.md`)
- `packages.<system>.antigravity-plugin` (Antigravity plugin with `mcp_config.json`, `SessionStart`/`PreToolUse`/`PostToolUse` hooks, and `SKILL.md`)
- `packages.<system>.codex-plugin` (Codex plugin with `.mcp.json` and `SKILL.md`)
- `packages.<system>.opencode-plugin` (OpenCode TypeScript plugin enforcing `session.title` parity)

Outside Nix, install the plugins, shared skill, and optional `launchd` plist with `agentelegraph setup` (which refuses to overwrite `/nix/store` symlinks):

```bash
agentelegraph setup --dry-run
agentelegraph setup --clients claude,agy,codex,opencode --service
```

Claude Code users can also install from the repository marketplace via `claude plugin marketplace add nhooey/agentelegraph`.

## Development checks

```bash
nix fmt
nix flake check
```

## Live four-agent integration test

Run a real end-to-end ring relay across Nix-packaged `claude`, `agy`, `codex`, and `opencode` CLIs against an ephemeral local broker and temporary SQLite database:

```bash
nix run .#integration-test
```

Pass `-- --agents claude,codex --keep-temp` to run a subset or preserve per-agent logs and the SQLite database for inspection.

## Declarative multiplexer integration test driver

Run the declarative `plan` -> `apply` -> `verify` -> `teardown` integration suite in an isolated `tmux` server or run-scoped `cmux` workspace (`tools/agentelegraph-mux-e2e --help`):

```bash
nix run .#mux-integration-test -- --help
nix run .#mux-integration-test -- run --backend tmux --scenario mock
```

## Upstream `agy` workaround retirement canaries

Verify whether tracked upstream Antigravity CLI (`agy`) bugs still reproduce in the installed `agy` binary against an isolated local mock MCP server (`check-agy-workarounds --help`):

```bash
nix run .#check-agy-workarounds -- --dry-run --json
nix run .#check-agy-workarounds -- --check all
```

Exit code `0` means the upstream bugs still reproduce (keep the workarounds), `1` means one or more bugs are fixed (and prints which workaround files can be removed), and `2` means the probe was inconclusive.
