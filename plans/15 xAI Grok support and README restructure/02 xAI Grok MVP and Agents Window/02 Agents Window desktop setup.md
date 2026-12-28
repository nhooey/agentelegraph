---
state: implemented
needs:
  - data-driven-setup-and-client-registry
touches:
  - src/setup/mod.rs
  - src/cli/args.rs
  - src/cli/config/setup.rs
observed-commit: d50c901
---

# Agents Window desktop setup

## Observed state

`SetupClient` supports only `ClaudeDesktop` as a desktop MCP target, leaving xAI's Agents Window desktop app (`~/.cursor/mcp.json`) requiring manual JSON configuration.

## Desired state

- `SetupClient::AgentsWindow` is exposed via `agentelegraph setup --clients agents-window` (with `grok-desktop` CLI value alias) and uses the shared `merge_mcp_servers_json` helper to write `mcpServers.agentelegraph_broker` into `~/.cursor/mcp.json`.
- Both default stdio `agentelegraph mcp-proxy` and `--direct-http` (`url` + `type: "http"`) transport modes render valid `~/.cursor/mcp.json` entries while preserving all pre-existing `mcpServers` entries and unrelated top-level keys.
- When `--clients` is omitted, `detect_installed_clients` auto-includes `SetupClient::AgentsWindow` strictly when `~/.cursor/` already exists as a directory, and `apply_plan` refuses to overwrite `/nix/store` symlinks.

### Check

- Unit tests in `src/setup/mod.rs` cover creating `~/.cursor/mcp.json` from scratch, non-destructively merging into an existing Cursor/Agents Window config with other MCP servers, handling both `StdioProxy` and `DirectHttp` transports, auto-detecting only when `~/.cursor/` exists, and rejecting `/nix/store` symlinks.
- CLI arg parsing tests confirm `--clients agents-window` and `--clients grok-desktop` both resolve to `SetupClient::AgentsWindow`.

## Transition

1. Add `SetupClient::AgentsWindow` and its declarative `DesktopJsonClientSpec` entry pointing to `~/.cursor/mcp.json` (`auto_detect_dir: ~/.cursor`) in `src/setup/mod.rs`.
2. Add `SetupClientArg::AgentsWindow` (`#[value(name = "agents-window", alias = "grok-desktop")]`) in `src/cli/args.rs`.
3. Add unit tests covering fresh creation, non-destructive merge, transport modes, auto-detection gating, and `/nix/store` symlink protection.
