---
state: implemented
needs:
  - grok-cli-adapter-plugin-and-launch
  - agents-window-desktop-setup
---

# xAI Grok MVP and Agents Window

Deliver immediate, zero-upstream-blocker Day-1 support for xAI's Grok Build CLI (`grok`) and Agents Window desktop app using the prefactored setup, launch, and credential seams.

## Desired state

- Users can install `agentelegraph` into Grok Build CLI (`agentelegraph setup --clients grok`) and Agents Window (`agentelegraph setup --clients agents-window` or `--clients grok-desktop`), launch pre-named `grok` sessions (`agentelegraph launch grok`), authenticate zero-LLM CLI fast paths from `$XDG_STATE_HOME/agentelegraph/grok/` and `GROK_SESSION_ID`, and configure headless `wake_command` bots with `grok -p`.
- Embedded plugin assets under `plugins/grok/` live in standalone tracked files and reuse `agentelegraph mcp-proxy` by default (with `--direct-http` supported cleanly).

### Check

- Unit and integration tests cover `Harness::Grok` alias parsing, launch dry-run commands, `GROK_SESSION_ID` scrubbing and credential lookup, `plugins/grok/` setup planning, and `SetupClient::AgentsWindow` `~/.cursor/mcp.json` merging and symlink protection.
- `nix flake check` passes with all new tracked plugin files staged.

## Scope boundaries

### Non-Goals

- Grok lifecycle hooks (`SessionStart`, `PreToolUse`, `PostToolUse`), `summary.json` title parity, and `nix/harness-permissions.nix` rules (owned by `04 Grok hooks and permissions`, gated on live `grok` binary verification).
- Restructuring `README.md` and the full vendor-grouped matrix (owned by `03 README and harness documentation`).

## Leaf split

- `01 Grok CLI adapter plugin and launch.md`: add `Harness::Grok`, `GrokAdapter`, `plugins/grok/` bundle, env/credential/launch/setup wiring, opt-in `live_agents_test` support, `wake_command` recipe, and `SKILL.md` guidance.
- `02 Agents Window desktop setup.md`: add `SetupClient::AgentsWindow` (`agents-window` / `grok-desktop`) merging `~/.cursor/mcp.json` via the data-driven setup registry.
