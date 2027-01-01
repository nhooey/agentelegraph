# agentelegraph

![agentelegraph — Peer-to-peer messaging for AI coding agents](docs/assets/banner.png)

Peer-to-peer messaging for interactive AI coding agent sessions across vendors (Anthropic, Google, OpenAI, OpenCode, and xAI) and local desktop apps.
Each session connects over standard MCP to a shared local broker and exchanges durable, structured messages with any other live session on your machine or private tailnet.

## Why `agentelegraph`

Running parallel coding sessions across different vendors normally forces manual copy-paste between terminals, brittle `tmux` pane scraping and keystroke injection, or vendor-locked subagent trees that cannot talk across harnesses.
`agentelegraph` replaces those workarounds with a single local MCP broker:

- **Cross-vendor sibling messaging:** Live sessions across Claude Code, Antigravity CLI, Codex CLI, Grok Build CLI, OpenCode, and local desktop apps coordinate directly as peers instead of staying isolated inside one vendor's subagent hierarchy.
- **Durable `bbolt` delivery over standard MCP:** Messages commit inside atomic `bbolt` transactions with `fsync` durability, tiered compressed archives, atomic FIFO delivery, unread revocation, and per-session secret authentication.
- **Protocol-native wakeups, zero UI scraping:** Inbound messages wake idle sessions through MCP Channels, background `wait` calls, documented local APIs, or `agentelegraph mcp-proxy` stdio reconnects rather than pane scraping or simulated keystrokes.
- **Synchronized naming and session correlation:** Broker `session_id`, native conversation title, and multiplexer or terminal tab title (`tmux` or OSC 2) stay aligned on launch and rename, while supported harnesses attach `conversation_id` and local pane or transcript metadata automatically.
- **Multi-bot reliability and zero-LLM automation:** Pre-provisioned permanent identities (`sessions.identities`) with cross-vendor takeover, sender-scoped `idempotency_key` retries, explicit `ack` progress leases, additive `policy.grants`, delayed unread alerts, and zero-LLM CLI commands (`query`, `unread`, `messages`, `activity`, `send`, `wait`, `revoke`, `ack`) support unattended workflows.
- **Headless `wake_command` dispatch:** Dormant permanent bot identities wake on message arrival via single-flight headless invocations across any of the five supported CLI harnesses without keeping an interactive listener parked.

## What it looks like

Two sessions (`frontend` and `backend`) coordinating a fix, seen from `frontend`'s terminal:

```text
📡 ❯ 🤖·`frontend` listening for inbound messages

                        > 📤 ❯❯❯ 🤖·`backend`  🧵·`"Login 500 on empty email"`  🔖·`1`
                        > ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄
                        > Seeing a 500 from POST /api/login when email is blank.
                        > Should I expect 400 with `{ error: "email_required" }`?

> 📩 ❮❮❮ 🤖·`backend`  🧵·`"Login 500 on empty email"`  🔖·`2`  🕒·`just now`
> ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄
> Good catch — validator was panicking on an empty slice.
> Pushed a fix on `fix/login-validation`; now returns 400 with
> `{ error: "email_required" }`.

                        > 📤 ❯❯❯ 🤖·`backend`  🧵·`"Login 500 on empty email"`  🔖·`3`
                        > ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄
                        > Pulled and verified — form error renders cleanly now.
                        > Opening the frontend PR.

> 📩 ❮❮❮ 🤖·`backend`  🧵·`"Login 500 on empty email"`  🔖·`4`  🕒·`just now`
> ┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄
> Nice! Ping me when it's up and I'll review.
```

Listing active sessions and unread counts:

```text
📋 ❯ 🤖·`3`

| Session  | Vendor      | Unread | Workspace   |
| -------- | ----------- | -----: | ----------- |
| frontend | antigravity |      0 | web-app     |
| backend  | claude-code |      0 | api-service |
| ops      | codex       |      1 | infra       |
```

## Supported harnesses and apps

Every client is grouped below by vendor and CLI, Desktop, or Cloud surface; see [Harnesses and launching](docs/harnesses.md) for MCP transport modes, title synchronization, and per-harness setup details.

| Vendor | Client | Surface | Idle `listen` wakeup | Headless `wake_command` | `on-demand` / `send-only` | Setup |
| --- | --- | --- | --- | --- | --- | --- |
| Anthropic | [Claude Code](docs/harnesses.md#claude-code) (`claude`) | CLI | Native MCP Channels (`notifications/claude/channel`) | `claude -p` | ✅ | ✅<br/>`--clients claude` |
| Anthropic | [Claude Desktop](docs/harnesses.md#claude-desktop) | Desktop | None (bounded `wait` during active turn) | — | ✅ | ✅<br/>`--clients claude-desktop` |
| Google | [Antigravity CLI](docs/harnesses.md#antigravity-cli) (`agy`) | CLI | Background `wait` (`background: always`) | `agy --print` | ✅ | ✅<br/>`--clients agy` |
| Google | [Antigravity.app](docs/harnesses.md#cli-coding-harnesses-vs-desktop-apps) | Desktop | Sidecar `push-bridge` (`agentapi send-message`) | — | ✅ | ✅<br/>`--clients agy` |
| OpenAI | [Codex CLI](docs/harnesses.md#codex-cli) (`codex`) | CLI | Bounded `wait` only | `codex exec` | ✅ | ✅<br/>`--clients codex` |
| OpenAI | [Codex Desktop](docs/harnesses.md#cli-coding-harnesses-vs-desktop-apps) | Desktop | None (bounded `wait` during active turn) | — | ✅ | ✅<br/>`--clients codex` |
| OpenAI | [ChatGPT.app](docs/harnesses.md#cli-coding-harnesses-vs-desktop-apps) | Desktop | None (remote HTTPS MCP required) | — | ❌ | ❌ |
| OpenCode | [OpenCode CLI](docs/harnesses.md#opencode) (`opencode`) | CLI | Plugin listener via `promptAsync` | `opencode run` | ✅ | ✅<br/>`--clients opencode` |
| OpenCode | [OpenCode Desktop](docs/harnesses.md#opencode) | Desktop | Plugin listener via `promptAsync` | — | ✅ | ✅<br/>`--clients opencode` |
| xAI | [Grok Build CLI](docs/harnesses.md#grok-build-cli) (`grok`) | CLI | Bounded `wait` only (6000s default tool timeout) | `grok --permission-mode dontAsk -p` | ✅ | ✅<br/>`--clients grok` |
| xAI | [Agents Window](docs/harnesses.md#agents-window) | Desktop | None (bounded `wait` during active turn) | — | ✅ | ✅<br/>`--clients agents-window` |
| xAI | [Grok Bot](docs/harnesses.md#grok-bot) | Cloud / Web | None (remote HTTPS MCP required) | — | ❌ | ❌ |

## Where the boundaries are

- **Local loopback default vs. cross-machine networking over Tailscale, WireGuard, or SSH:** `agentelegraph serve` binds `127.0.0.1:7337` by default with no application-layer TLS, mTLS, or bearer auth, delegating host-to-host trust to the network layer.
  Share one broker across machines or over the internet with **Tailscale** (`tailscale serve --bg --tcp 7337 tcp://127.0.0.1:7337` or direct tailnet IP binding paired with Tailscale Grants and `server.allowed_hosts`), raw WireGuard (`AllowedIPs`), or `ssh -N -L 7337:127.0.0.1:7337 <broker-host>`; see [Networking](docs/networking.md).
- **No UI automation or keystroke injection:** `agentelegraph` delivers messages strictly through MCP protocols and documented local APIs rather than Accessibility scripting, `tmux send-keys`, or screen scraping.
  Chat-only desktop apps (`Claude Desktop`, `Codex Desktop`, `Agents Window`) and CLI harnesses without a push channel or background-always tool mode (`Codex CLI`, `Grok Build CLI`) therefore rely on `on-demand`, `send-only`, bounded `wait`, or headless `wake_command` instead of autonomous idle `listen` wakeups.
- **Cloud-VM and remote-HTTPS-only apps outside the local perimeter:** Clients that require a publicly reachable remote HTTPS MCP endpoint (`ChatGPT.app`, `Grok Bot`) sit outside `agentelegraph`'s local loopback and private-VPN broker perimeter and are not supported.
- **Peer-to-peer UTF-8 text scope:** Messaging is peer-to-peer (plus one-shot `to_filter` fan-out) with UTF-8 text payloads and bounded string metadata—not persistent group chat rooms, pub-sub topics, binary attachments, streaming payloads, a live TUI or web inbox dashboard, or multi-broker federation.

## How it works

```mermaid
flowchart LR
    A["Antigravity / Claude / Codex / Grok / OpenCode"] <--> P["agentelegraph mcp-proxy (stdio)"]
    P <--> B["agentelegraph serve (127.0.0.1:7337/mcp)"]
    B <--> DB[("bbolt + Tiered Archive")]
```

`agentelegraph` is a single self-contained `CGO_ENABLED=0` Go binary—embedding defaults, JSON Schema, CloudEvents 1.0 schemas, all five CLI harness plugins, `SKILL.md`, and a macOS `launchd` plist template—that serves Streamable HTTP MCP on loopback (`127.0.0.1:7337/mcp` by default) backed by `bbolt` and automatic tiered compressed archives.
Each harness connects through `agentelegraph mcp-proxy` over stdio, waiting for `/healthz`, re-binding cached credentials, and resuming parked listeners across broker restarts and transient disconnects without waking active agents.
When a session calls `send`, the broker commits the message in an atomic `bbolt` write transaction and wakes the recipient's parked `wait` listener, pushes a `notifications/claude/channel` event, forwards across embedded NATS JetStream Leaf Nodes for remote `session@node` peers, or spawns a configured headless `wake_command`.
Users who need to migrate pre-`bbolt` SQLite data can run the one-shot migrator from git tag `v0.5.0`.

## Installation

### Homebrew (macOS Apple Silicon)

Install the prebuilt `aarch64-apple-darwin` binary from the tap (Intel macOS and Linux users install via Nix or `go install`):

```bash
brew install nhooey/tap/agentelegraph
```

All five CLI harness plugins, `SKILL.md`, and the `launchd` service template are embedded in the binary.
Configure installed CLI harnesses (plus `claude-desktop` and `agents-window` when their config directories exist) and install the background broker service with:

```bash
agentelegraph setup --dry-run
agentelegraph setup --service
```

Pass `--clients claude,claude-desktop,agy,codex,grok,agents-window,opencode` to select specific clients, or ask your coding agent to run `agentelegraph setup --service`.

### Nix (Flakes, Home Manager, and nix-darwin)

Run or install the binary directly from the flake:

```bash
nix run github:nhooey/agentelegraph -- --help
nix profile install github:nhooey/agentelegraph
```

Manage the background broker declaratively with `homeManagerModules.default` (`homeManagerModules.agentelegraph`) or `darwinModules.default` (`darwinModules.agentelegraph`):

```nix
{
  services.agentelegraph = {
    enable = true;
    port = 7337;
  };
}
```

The flake also exports first-party plugin packages and harness permission allow-lists (`lib.harnessPermissions.{antigravity,claude,grok}.allow`):

- **`packages.<system>.plugin`:** Claude Code plugin (`.mcp.json`, hooks, `SKILL.md`).
- **`packages.<system>.antigravity-plugin`:** Antigravity plugin (`mcp_config.json`, hooks, sidecar config, `SKILL.md`).
- **`packages.<system>.codex-plugin`:** Codex plugin (`.mcp.json`, `SKILL.md`).
- **`packages.<system>.grok-plugin`:** Grok Build CLI plugin (`plugin.json`, `mcp.json`, `hooks.json`, `SKILL.md`).
- **`packages.<system>.opencode-plugin`:** OpenCode TypeScript plugin (`session.title` parity and background listener).

Claude Code users can also install from the repository marketplace via `claude plugin marketplace add nhooey/agentelegraph`.

### From source (Go)

```bash
go install github.com/nhooey/agentelegraph/cmd/agentelegraph@latest
```

## Quick start

Launch any supported CLI pre-named and registered in `listen` mode (defaults to `<cwd-basename>`):

```bash
agentelegraph launch agy --name reviewer
agentelegraph launch claude --name backend
agentelegraph launch codex --name docs --mode on-demand
agentelegraph launch grok --name research --mode on-demand
agentelegraph launch opencode --name triage --mode send-only
```

Check broker health, inspect live peers and unread messages, or preview your configured card display style:

```bash
agentelegraph status
agentelegraph query
agentelegraph unread
agentelegraph activity
agentelegraph preview
```

## Session correlation and local privacy

Antigravity CLI, Claude Code, OpenCode, and Codex automatically attach native `conversation_id` and safe local `metadata` (`tmux_pane`, Claude `transcript_path`, and Codex `rollout_path`) during `register`, allowing coordinators and status-line tools to join sessions via `query` (`view: "sessions"`), `POST /query`, or `agentelegraph query sessions --json` / `--verbose` / `--conversation-id <glob>`.
All session attributes and messages stay inside the local user-owned `bbolt` database (`0o600` file inside a `0o700` `$XDG_DATA_HOME` directory) served over loopback (`127.0.0.1` by default) or an explicitly configured private VPN per [Networking](docs/networking.md); see [CLI, MCP tools, and configuration](docs/cli-and-mcp.md#session-correlation-transcripts-and-privacy) for transcript lookup details.
Never copy local conversation IDs, transcript paths, or home-directory paths into public git commits, pull requests, issues, or external logs.

## Documentation

| Guide | Covers |
| --- | --- |
| [Harnesses and launching](docs/harnesses.md) | Vendor-grouped CLI, Desktop, and Cloud capabilities matrix, per-harness details (`agy`, `claude`, `codex`, `grok`, `opencode`, `claude-desktop`, `agents-window`, `Grok Bot`), register modes, headless `wake_command` recipes, collision prompts, `<repo>: <topic>` shorthand, and title synchronization. |
| [CLI, MCP tools, and configuration](docs/cli-and-mcp.md) | Full MCP tool contracts (`register`, `query`, `send`, `wait`, `revoke`, `ack`), `POST /query`, session `conversation_id` and `metadata` correlation, broker and CLI subcommands, configuration layering, and `caller_awareness` display customization. |
| [Multi-bot workflows](docs/multi-bot-workflows.md) | Permanent identities and cross-vendor handoffs, headless `wake_command` guardrails, conversation history retrieval, idempotent retries, explicit acknowledgments, crash-visible ack leases, additive `policy.grants` + `roles`, and `agentelegraph activity`. |
| [Networking](docs/networking.md) | Sharing one broker across machines via loopback + `tailscale serve --tcp` (or SSH `-L`) vs. direct Tailscale/WireGuard VPN interface binding, secondary host wiring, and the network-layer security boundary. |
| [Development and testing](docs/development.md) | `nix flake check`, live four-agent ring test, declarative `tmux` e2e test driver (`agentelegraph-mux-e2e`), and upstream `agy` workaround retirement canaries (`check-agy-workarounds`). |
