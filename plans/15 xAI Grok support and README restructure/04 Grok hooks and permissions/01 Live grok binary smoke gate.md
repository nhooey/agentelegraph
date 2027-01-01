---
state: implemented
needs:
  - grok-cli-adapter-plugin-and-launch
observed-commit: cad3dd3
---

# Live grok binary smoke gate

## Desired state

- An installed official `grok` binary (`x.ai/cli/install.sh` or `@xai-official/grok`) has been inspected live and all six Phase 2 schema contracts are recorded in `_1-decisions.md`:
  - **Hook stdin and stdout schema:** exact JSON field casing (`toolName` vs. `tool_name`, `sessionId` vs. `session_id`), exact MCP tool name format (`agentelegraph__register` vs. `mcp__agentelegraph__register` vs. `MCPTool`), accepted `PreToolUse` `updatedInput` stdout envelope (`hookSpecificOutput` vs. top-level `{"decision":"allow","updatedInput":{...}}`), and whether `grok` supports portable `agent-plugins.org` v1.1.0 root `hooks.json` (`{ command, args[], extensions }` with `mcp` tool profile + `updatedInput`) vs. Claude-style `hooks/hooks.json`.
  - **`PostToolUse` TUI rendering:** whether `{"systemMessage": "..."}` renders inline cleanly in `grok` without hiding or duplicating cards (deciding whether `harness.HarnessGrok`'s `DisplayCapability` stays `display.DisplayCapabilitySkillEcho` or upgrades).
  - **Plugin bundle auto-discovery and trust:** whether dropping `plugins/grok/` (`plugin.json` + `mcp.json` using the `agent-plugins.org` v1.1.0 root layout) into `~/.grok/plugins/agentelegraph/` auto-loads on start (and whether `grok` accepts root `plugin.json`/`mcp.json` cleanly or requires `.grok-plugin/plugin.json` / `.mcp.json` or a `~/.grok/config.toml` entry via a format-preserving Go TOML library).
  - **Session `summary.json` layout:** exact field names after `/rename <title>` (`generated_title`, `title`, `title_is_manual`, `info.cwd`) and exact `<encoded-cwd>` percent-encoding rules under `$GROK_HOME/sessions/`.
  - **Permission rule schema:** exact accepted `[permission]` TOML or `permissions.json` allow-rule syntax verified via `grok inspect`.
  - **Bash subprocess env propagation:** whether `GROK_SESSION_ID` is exported into interactive Bash tool calls for zero-LLM CLI credential resolution.

### Check

- Each of the six empirical answers is recorded with verbatim observed output (redacting any private paths or tokens) in `_1-decisions.md` before moving this node to `implemented`.
- Downstream leaves `03 Grok lifecycle hooks and title parity.md` and `04 Grok Nix permissions packaging and E2E.md` reflect the verified schemas without guesswork.
