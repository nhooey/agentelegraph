---
state: proposed
needs:
  - grok-cli-adapter-plugin-and-launch
---

# Live grok binary smoke gate

## Desired state

- An installed official `grok` binary (`x.ai/cli/install.sh` or `@xai-official/grok`) has been inspected live and all six Phase 2 schema contracts are recorded in `_1-decisions.md`:
  - **Hook stdin and stdout schema:** exact JSON field casing (`toolName` vs. `tool_name`, `sessionId` vs. `session_id`), exact MCP tool name format (`agentelegraph__register` vs. `mcp__agentelegraph__register` vs. `MCPTool`), and accepted `PreToolUse` `updatedInput` stdout envelope (`hookSpecificOutput` vs. top-level `{"decision":"allow","updatedInput":{...}}`).
  - **`PostToolUse` TUI rendering:** whether `{"systemMessage": "..."}` renders inline cleanly in `grok` without hiding or duplicating cards (deciding whether `GrokAdapter::display_capability` stays `SkillEcho` or upgrades).
  - **Plugin bundle auto-discovery and trust:** whether dropping `plugins/grok/` into `~/.grok/plugins/agentelegraph/` auto-loads on start (and preferred manifest path `.grok-plugin/plugin.json` vs. `.claude-plugin/plugin.json` vs. root `plugin.json`) or requires a `~/.grok/config.toml` entry via `toml_edit`.
  - **Session `summary.json` layout:** exact field names after `/rename <title>` (`generated_title`, `title`, `title_is_manual`, `info.cwd`) and exact `<encoded-cwd>` percent-encoding rules under `$GROK_HOME/sessions/`.
  - **Permission rule schema:** exact accepted `[permission]` TOML or `permissions.json` allow-rule syntax verified via `grok inspect`.
  - **Bash subprocess env propagation:** whether `GROK_SESSION_ID` is exported into interactive Bash tool calls for zero-LLM CLI credential resolution.

### Check

- Each of the six empirical answers is recorded with verbatim observed output (redacting any private paths or tokens) in `_1-decisions.md` before moving this node to `implemented`.
- Downstream leaves `03 Grok lifecycle hooks and title parity.md` and `04 Grok Nix permissions packaging and E2E.md` reflect the verified schemas without guesswork.
