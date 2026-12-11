---
state: proposed
needs:
  - mcp-catalog-and-envelope
  - uniform-query-cli
touches:
  - plugins/harnesses/antigravity/mcp_config.json
  - plugins/harnesses/claude/hooks/hooks.json
  - plugins/harnesses/opencode/agentelegraph.ts
  - src/hooks/mod.rs
  - src/hooks/claude/
  - src/hooks/antigravity/
  - src/cli/hook/
  - src/core/display/table.rs
  - src/bin/mux_e2e/
  - skills/agentelegraph/SKILL.md
  - README.md
observed-commit: b784864
---

# Breaking refactor migration across plugins, hooks, docs, and E2E tests

## Observed state

Harness plugins, Rust hooks, documentation, and E2E drivers hardcode the legacy MCP tool names (`list_sessions`, `send_message`, `revoke_message`, `wait_for_message`), `GET /sessions`, and `agentelegraph sessions`:
- `plugins/harnesses/antigravity/mcp_config.json` lists `list_sessions`, `send_message`, `revoke_message`, and `wait_for_message`.
- `plugins/harnesses/claude/hooks/hooks.json` matches `mcp__.*agentelegraph.*wait_for_message`.
- `plugins/harnesses/opencode/agentelegraph.ts` intercepts `wait_for_message` and spawns secondary `wait_for_message` listeners.
- `src/hooks/mod.rs`, `src/hooks/claude/`, `src/hooks/antigravity/`, and `src/cli/hook/` match `wait_for_message` and `list_sessions`.
- `skills/agentelegraph/SKILL.md`, `README.md`, and `src/bin/mux_e2e/` reference legacy tool names and `agentelegraph sessions`.

## Desired state

- Every harness plugin and hook targets the consolidated five-tool MCP surface (`register`, `query`, `send`, `revoke`, `wait`) with zero stale legacy tool-name matchers:
  - `plugins/harnesses/antigravity/mcp_config.json` configures `register`, `query`, `send`, `revoke`, and `wait` (preserving `background: always` and `timeoutSeconds: -1` on `wait`).
  - `plugins/harnesses/claude/hooks/hooks.json`, `src/hooks/` (`mod.rs`, `claude/`, `antigravity/`), and `src/cli/hook/` match `wait` (and `register` / `query` / `send` / `revoke`) and handle `CommandEnvelope` payloads including optional `caller_awareness`.
  - `plugins/harnesses/opencode/agentelegraph.ts` invokes and intercepts `wait` cleanly.
- `skills/agentelegraph/SKILL.md` and `README.md` document:
  - The uniform `query` tool, `POST /query`, and `agentelegraph query` / `messages` / `unread` commands.
  - Quoted-metadata `toolSummary` placeholder substitution in `skills/agentelegraph/SKILL.md` (`## Rendering broker output`), instructing callers to substitute `<placeholders>` with actual quoted field values and omit unset optional clauses.
  - Piggybacked `caller_awareness` footers (outbound-unread visibility before timeouts fire, plus mid-turn inbound unread counts) and their `config/defaults.yaml` knobs.
  - Explicit breaking-change migration table mapping legacy tools, HTTP routes, and CLI subcommands (`list_sessions` -> `query`, `send_message` -> `send`, `revoke_message` -> `revoke`, `wait_for_message` -> `wait`, `GET /sessions` -> `POST /query`, `agentelegraph sessions|list` -> `agentelegraph query`).
- `agentelegraph preview` (`src/core/display/table.rs`) renders example `toolSummary` lines using the quoted-metadata templates, and MCP, preview, unit, integration, and `src/bin/mux_e2e/` multiplexer E2E suites pass end to end against the unified surface.

## Transition

- Update `plugins/harnesses/antigravity/mcp_config.json`, `plugins/harnesses/claude/hooks/hooks.json`, and `plugins/harnesses/opencode/agentelegraph.ts` to the five consolidated tool names.
- Update `is_wait_for_message_tool_name` (to `is_wait_tool_name`) and all hook matchers and tests in `src/hooks/mod.rs`, `src/hooks/claude/`, `src/hooks/antigravity/`, and `src/cli/hook/`.
- Update `skills/agentelegraph/SKILL.md` (`## Rendering broker output` placeholder substitution with quoted values and omitted optional clauses, plus consolidated tool docs), `README.md`, `agentelegraph preview` (`src/core/display/table.rs`), MCP/preview tests, and `src/bin/mux_e2e/` E2E drivers and fixtures to use `query`, `send`, `revoke`, `wait`, `POST /query`, and `agentelegraph query`.
- Run `cargo test`, `nix run .#mux-integration-test` (where applicable), and `nix flake check` to verify end-to-end parity across all harnesses.
