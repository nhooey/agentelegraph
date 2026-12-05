---
state: implemented
needs: [session-name-hooks]
touches: [skills/, plugins/]
observed-commit: 815150a
---

# Shared skill and manifests

## Observed state

The repository has no `skills/agentelegraph/SKILL.md` protocol skill and no `plugins/` directory for Claude Code, Antigravity, Codex, or OpenCode.

## Desired state

- `skills/agentelegraph/SKILL.md` is the single source of truth describing how agents name their session, call `register`, discover peers via `list_sessions`, send messages with `send_message`, and receive messages via `wait_for_message` or Claude Channels.
- `plugins/claude/` contains `.claude-plugin/plugin.json`, `.mcp.json` (`http://127.0.0.1:7337/mcp`), and `hooks/hooks.json` invoking `agentelegraph hook claude-pre-register` on `mcp__agentelegraph__register`.
- `plugins/antigravity/` contains `plugin.json`, `mcp_config.json` (`http://127.0.0.1:7337/mcp`), and `hooks.json` invoking `agentelegraph hook antigravity-pre-register` on `agentelegraph:register`.
- `plugins/codex/` contains `.codex-plugin/plugin.json` and `.mcp.json` (`http://127.0.0.1:7337/mcp`).
- `plugins/opencode/agentelegraph.ts` intercepts `tool.execute.before` for `agentelegraph_register`, ensures `session.title` is set via OpenCode's SDK client, and enforces `args.session_id === session.title`.
- Raw hook commands in `plugins/` default to `agentelegraph` on `PATH` so non-Nix installs work directly while Nix `postPatch` pins the store path.

## Transition

- Write `skills/agentelegraph/SKILL.md` following one-sentence-per-line Markdown hygiene.
- Create `plugins/claude/`, `plugins/antigravity/`, `plugins/codex/`, and `plugins/opencode/agentelegraph.ts`.
- Validate all JSON manifests with `jq` and verify hook command invocations match the CLI subcommands.
