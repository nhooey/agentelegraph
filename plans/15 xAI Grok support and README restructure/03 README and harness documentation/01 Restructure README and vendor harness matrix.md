---
state: implemented
needs:
  - grok-cli-adapter-plugin-and-launch
  - agents-window-desktop-setup
touches:
  - README.md
  - docs/harnesses.md
  - docs/networking.md
observed-commit: d50c901
---

# Restructure README and vendor harness matrix

## Observed state

`README.md` opens straight into a terminal transcript and a 12-bullet feature list without explaining why to use `agentelegraph` over manual copy-paste, tmux scraping, or vendor-locked subagents, omits a vendor-grouped CLI versus Desktop capabilities matrix in the README, and buries cross-machine Tailscale and remote-MCP boundaries under a short "Not built yet" list.

## Desired state

- `README.md` opens cleanly with:
  - **Why `agentelegraph`:** concise problem statement and value proposition explaining cross-vendor sibling-session messaging, durable SQLite delivery over standard MCP, zero keystroke/pane-scraping hacks, synchronized naming, multi-bot reliability, and headless `wake_command` support.
  - **What it looks like:** existing concise terminal transcript and session table.
  - **Supported harnesses and apps (grouped by vendor and CLI/Desktop):** one scannable Markdown table covering **Anthropic** (`Claude Code`, `Claude Desktop`), **Google** (`Antigravity CLI`, `Antigravity.app`), **OpenAI** (`Codex CLI`, `Codex Desktop`, `ChatGPT.app`), **OpenCode** (`OpenCode CLI`, `OpenCode Desktop`), and **xAI** (`Grok Build CLI`, `Agents Window`, `Grok Bot`), showing `Vendor`, `Client`, `Surface`, `Idle listen wakeup`, `Headless wake_command`, `on-demand / send-only`, and `Setup` status.
  - **Where the boundaries are:** explicit section detailing (a) local loopback default vs. cross-machine/over-the-internet deployment over **Tailscale** (`tailscale serve --bg --tcp 7337 tcp://127.0.0.1:7337` or direct tailnet IP + Tailscale Grants + `server.allowed_hosts`), WireGuard, or SSH `-L` linking to `docs/networking.md`; (b) no UI automation or keystroke injection (explaining why chat-only desktop apps and non-push CLIs use bounded `wait`, `on-demand`, or headless `wake_command`); (c) cloud-VM / remote-HTTPS-only apps (`ChatGPT.app`, `Grok Bot`) outside the local-broker perimeter; and (d) peer-to-peer UTF-8 text scope vs. persistent chat rooms, web dashboards, and multi-broker federation.
  - **How it works, installation, quick start, privacy, and documentation index:** tightened with zero duplication of deep reference prose that belongs in `docs/`.
- `docs/harnesses.md` mirrors the exact same vendor-grouped CLI/Desktop capabilities matrix (expanded with MCP transport and title-sync details), adds dedicated **Grok Build CLI**, **Agents Window**, and **Grok Bot** sections plus `grok -p` in the headless `wake_command` table, and keeps every flag and path aligned with `README.md` and `docs/networking.md`.

### Check

- Every Markdown file obeys one-sentence-per-line formatting and contains zero private repo names, local home paths, or unimplemented claims.
- Every client row, CLI `--clients` value, `wake_command` recipe, idle-wakeup capability, and Tailscale boundary matches across `README.md`, `docs/harnesses.md`, `docs/networking.md`, and the Rust codebase.
- `nix flake check` passes cleanly.

## Transition

1. Reorganize `README.md` into the progressive-disclosure outline (`Why agentelegraph` → `What it looks like` → `Supported harnesses and apps` vendor × CLI/Desktop table → `Where the boundaries are` → `How it works` → `Installation` → `Quick start` → `Session correlation and local privacy` → `Documentation`).
2. Update `docs/harnesses.md` to group its capabilities matrix by vendor and CLI/Desktop surface matching `README.md`, adding Grok Build CLI (`grok`), Agents Window (`--clients agents-window` / `~/.cursor/mcp.json`), Grok Bot, and the `["grok", "--permission-mode", "dontAsk", "-p", "<prompt>"]` `wake_command` row.
3. Verify cross-links with `docs/networking.md` and confirm one-sentence-per-line formatting across all modified `.md` files.
