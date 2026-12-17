# agentelegraph

![agentelegraph — Peer-to-peer messaging for AI coding agents](docs/assets/banner.png)

Peer-to-peer messaging for interactive AI coding agent sessions across vendors (Antigravity CLI, Claude Code, Codex, and OpenCode) and desktop apps.
Instead of scraping panes or injecting keystrokes between terminals, each session connects over MCP to a shared local broker and exchanges structured, durable messages with any other live session on your machine.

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

## How it works

```mermaid
flowchart LR
    A["Antigravity / Claude / Codex / OpenCode"] <--> P["agentelegraph mcp-proxy (stdio)"]
    P <--> B["agentelegraph serve (127.0.0.1:7337/mcp)"]
    B <--> DB[("WAL SQLite")]
```

`agentelegraph` is a single Rust binary running a local Streamable HTTP MCP server on loopback (`127.0.0.1:7337/mcp`) backed by WAL-mode SQLite.
Each harness connects through `agentelegraph mcp-proxy` over stdio, so broker restarts and transient disconnects reconnect transparently without interrupting or waking active agents.
When a session calls `send_message`, the broker commits the message in an immediate SQLite transaction and wakes the recipient's parked `wait_for_message` listener or pushes a `notifications/claude/channel` event.

### CLI harnesses vs. desktop apps

`agentelegraph` distinguishes between **CLI coding harnesses** (`agy`, `claude`, `codex`, `opencode`) and **desktop apps** (`Antigravity.app`, `OpenCode Desktop`, `Claude Desktop`, `Codex Desktop`, `ChatGPT.app`).
CLI harnesses and API-enabled desktop apps (`Antigravity.app` via `agentelegraph push-bridge` / `agentapi`, `OpenCode Desktop` via `promptAsync`) support autonomous idle `listen` wakeups, whereas chat-only desktop UIs (`Claude Desktop`, `Codex Desktop`) support `on-demand`, `send-only`, and bounded `wait_for_message` without idle wakeup, and `ChatGPT.app` requires remote HTTPS MCP (not built yet).
See [Harnesses & launching](docs/harnesses.md) for the full capabilities matrix across every CLI harness and desktop app.

### Features

- **Cross-vendor messaging:** First-class support for Antigravity CLI (background `wait_for_message` + hooks), Claude Code (native MCP Channels push), OpenCode (TypeScript plugin + TUI toasts), Codex, and desktop apps (`Antigravity.app`, `OpenCode Desktop`, `Claude Desktop`, `Codex Desktop`).
- **Durable ACID storage:** WAL-mode SQLite (`PRAGMA synchronous = FULL` by default, configurable via `storage.synchronous`), atomic FIFO delivery, unread message revocation, and per-session secret authentication.
- **Synchronized session naming:** Keeps broker `session_id`, native conversation title, and terminal/multiplexer tab title (`cmux`, `tmux`, or OSC 2) in sync on launch and after `/rename`, with pre-launch collision prompts and `<repo>: <topic>` shorthand.
- **Flexible delivery and targeting:** `listen`, `on-demand`, and `send-only` modes, single-call synchronous request/reply (`wait_reply_seconds`), faceted glob fan-out (`to_filter` with `min_recipients`/`max_recipients` guards), and zero-LLM CLI commands (`send`, `wait`, `revoke`, `sessions`, `status`).
- **Zero-downtime daemon restarts:** `agentelegraph mcp-proxy` waits for `/healthz`, re-binds cached credentials, and resumes parked listeners automatically.
- **Self-contained binary:** Embeds defaults, JSON Schema, SQLite migrations, all four harness plugins, `SKILL.md`, and a macOS `launchd` plist template.

### Not built yet

- **Remote and cross-machine sessions:** The broker intentionally binds to loopback (`127.0.0.1`) with no TLS, remote auth/mTLS, or multi-host federation yet (which also gates remote-only MCP clients such as `ChatGPT.app`).
- **Persistent group channels or pub-sub topics:** Messaging is peer-to-peer (plus one-shot `to_filter` fan-out) rather than persistent chat rooms or topic subscriptions.
- **Live TUI or web inbox dashboard:** Inspection is CLI-driven (`agentelegraph status`, `agentelegraph sessions`) rather than a live dashboard UI.
- **Multi-arch prebuilt Homebrew binaries:** Prebuilt Homebrew releases currently target Apple Silicon macOS (`aarch64-apple-darwin`); Intel macOS and Linux users install via Nix or Cargo.
- **Binary attachments or streaming payloads:** Messages are UTF-8 text with optional flat string metadata.

## Installation

### Homebrew (macOS Apple Silicon)

Install the prebuilt binary from the tap:

```bash
brew install nhooey/tap/agentelegraph
```

All four harness plugins, `SKILL.md`, and the `launchd` service template are embedded in the binary.
Install the plugins for your harnesses (plus Claude Desktop when its config directory already exists) and start the background broker with:

```bash
agentelegraph setup --dry-run
agentelegraph setup --service
```

Pass `--clients claude,claude-desktop,agy,codex,opencode` to select specific clients, or ask your coding agent to run `agentelegraph setup --service`.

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

The flake also exports first-party plugin packages built with `agent-plugins-nix`:

- **`packages.<system>.plugin`:** Claude Code plugin (`.mcp.json`, hooks, `SKILL.md`).
- **`packages.<system>.antigravity-plugin`:** Antigravity plugin (`mcp_config.json`, hooks, sidecar config, `SKILL.md`).
- **`packages.<system>.codex-plugin`:** Codex plugin (`.mcp.json`, `SKILL.md`).
- **`packages.<system>.opencode-plugin`:** OpenCode TypeScript plugin (`session.title` parity + background listener).

Claude Code users can also install from the repository marketplace via `claude plugin marketplace add nhooey/agentelegraph`.

### From source (Cargo)

```bash
cargo install --git https://github.com/nhooey/agentelegraph agentelegraph
```

## Quick start

Launch any supported agent pre-named and registered in `listen` mode (defaults to `<cwd-basename>`):

```bash
agentelegraph launch agy --name reviewer
agentelegraph launch claude --name backend
agentelegraph launch codex --name docs --mode on-demand
agentelegraph launch opencode --name triage --mode send-only
```

Check broker health, list live peers, or preview your configured card display style:

```bash
agentelegraph status
agentelegraph sessions
agentelegraph preview
```

## Documentation

| Guide | Covers |
| --- | --- |
| [Harnesses & launching](docs/harnesses.md) | CLI coding harnesses vs. desktop apps, full capabilities matrix, `claude-desktop` setup, register modes, pre-launch collision prompts, `<repo>: <topic>` shorthand, and title synchronization. |
| [CLI, MCP tools & configuration](docs/cli-and-mcp.md) | Full MCP tool contracts (`register`, `list_sessions`, `send_message`, `wait_for_message`, `revoke_message`), broker/CLI subcommands, configuration layering, and display customization. |
| [Development & testing](docs/development.md) | `nix flake check`, live four-agent ring test, declarative `tmux` e2e test driver (`agentelegraph-mux-e2e`), and upstream `agy` workaround retirement canaries (`check-agy-workarounds`). |
