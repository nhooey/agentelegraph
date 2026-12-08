---
state: proposed
needs:
  - mcp-catalog-and-envelope
  - uniform-query-cli
touches:
  - plugins/antigravity/mcp_config.json
  - plugins/claude/hooks/hooks.json
  - plugins/opencode/agentelegraph.ts
  - src/hooks/mod.rs
  - src/hooks/claude.rs
  - src/hooks/antigravity.rs
  - skills/agentelegraph/SKILL.md
  - README.md
  - tools/
observed-commit: 3f9764e
---

# Breaking refactor migration across plugins, hooks, docs, and E2E tests

## Observed state

Harness plugins, Rust hooks, documentation, and E2E scripts hardcode the legacy MCP tool names (`list_sessions`, `send_message`, `revoke_message`, `wait_for_message`), `GET /sessions`, and `agentelegraph sessions`:
- `plugins/antigravity/mcp_config.json` lists `list_sessions`, `send_message`, `revoke_message`, and `wait_for_message`.
- `plugins/claude/hooks/hooks.json` matches `mcp__.*agentelegraph.*wait_for_message`.
- `plugins/opencode/agentelegraph.ts` intercepts `wait_for_message` and spawns secondary `wait_for_message` listeners.
- `src/hooks/mod.rs`, `src/hooks/claude.rs`, and `src/hooks/antigravity.rs` match `wait_for_message` and `list_sessions`.
- `skills/agentelegraph/SKILL.md`, `README.md`, and `tools/` reference legacy tool names and `agentelegraph sessions`.

## Desired state

- Every harness plugin and hook targets the consolidated five-tool MCP surface (`register`, `query`, `send`, `revoke`, `wait`) with zero stale legacy tool-name matchers:
  - `plugins/antigravity/mcp_config.json` configures `register`, `query`, `send`, `revoke`, and `wait` (preserving `background: always` and `timeoutSeconds: -1` on `wait`).
  - `plugins/claude/hooks/hooks.json` and `src/hooks/` (`mod.rs`, `claude.rs`, `antigravity.rs`) match `wait` (and `register` / `query` / `send` / `revoke`) and handle `CommandEnvelope` payloads including optional `caller_awareness`.
  - `plugins/opencode/agentelegraph.ts` invokes and intercepts `wait` cleanly.
- `skills/agentelegraph/SKILL.md` and `README.md` document:
  - The uniform `query` tool, `POST /query`, and `agentelegraph query` / `messages` / `unread` commands.
  - Piggybacked `caller_awareness` footers (outbound-unread visibility before timeouts fire, plus mid-turn inbound unread counts) and their `config/defaults.yaml` knobs.
  - Explicit breaking-change migration table mapping legacy tools, HTTP routes, and CLI subcommands (`list_sessions` -> `query`, `send_message` -> `send`, `revoke_message` -> `revoke`, `wait_for_message` -> `wait`, `GET /sessions` -> `POST /query`, `agentelegraph sessions|list` -> `agentelegraph query`).
- Unit, integration, and `tools/` multiplexer E2E suites pass end to end against the unified surface.

## Transition

- Update `plugins/antigravity/mcp_config.json`, `plugins/claude/hooks/hooks.json`, and `plugins/opencode/agentelegraph.ts` to the five consolidated tool names.
- Update `is_wait_for_message_tool_name` (to `is_wait_tool_name`) and all hook matchers/tests in `src/hooks/mod.rs`, `src/hooks/claude.rs`, and `src/hooks/antigravity.rs`.
- Update `skills/agentelegraph/SKILL.md`, `README.md`, and `tools/` E2E drivers and fixtures to use `query`, `send`, `revoke`, `wait`, `POST /query`, and `agentelegraph query`.
- Run `cargo test`, `nix run .#mux-integration-test` (where applicable), and `nix flake check` to verify end-to-end parity across all harnesses.
