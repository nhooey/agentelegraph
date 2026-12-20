---
state: implemented
needs:
  - mcp-catalog-and-envelope
  - uniform-query-cli
touches:
  - README.md
  - config/
  - dev/checks/default.nix
  - docs/
  - plugins/antigravity/
  - plugins/claude/hooks/hooks.json
  - plugins/opencode/
  - skills/agentelegraph/SKILL.md
  - src/bin/live_agents_test/
  - src/bin/mux_e2e/
  - src/cli/broker/
  - src/cli/daemon/push_bridge.rs
  - src/cli/harness/launch/name_prompt.rs
  - src/client/mod.rs
  - src/config/model.rs
  - src/core/display/
  - src/core/harness/antigravity.rs
  - src/core/query/mod.rs
  - src/hooks/
  - src/launch/
  - src/protocol/
  - src/proxy/
  - src/server/
  - src/setup/mod.rs
  - src/storage/sqlite/query/messages.rs
  - tests/
  - workarounds/harness/antigravity/src/canaries/cli.rs
---

# Breaking refactor migration across plugins, hooks, docs, and E2E tests

## Observed state

Harness plugins, Rust hooks, permissions, documentation, and E2E drivers hardcode the legacy MCP tool names (`list_sessions`, `send_message`, `revoke_message`, `wait_for_message`, `ack_message`), `GET /sessions`, and `agentelegraph sessions`:

- `plugins/antigravity/mcp_config.json` lists `list_sessions`, `send_message`, `revoke_message`, and `wait_for_message`.
- `plugins/claude/hooks/hooks.json` matches `mcp__.*agentelegraph.*wait_for_message`.
- `plugins/opencode/agentelegraph.ts` intercepts `wait_for_message` and spawns secondary `wait_for_message` listeners.
- `src/hooks/mod.rs`, `src/hooks/claude/`, `src/hooks/antigravity/`, `src/cli/harness/hook/`, and `src/proxy/state.rs` match `wait_for_message` and `list_sessions`.
- `nix/harness-permissions.nix`, `skills/agentelegraph/SKILL.md`, `README.md`, `docs/`, and `src/bin/mux_e2e/` reference legacy tool names and `agentelegraph sessions`.

## Desired state

- Every harness plugin, hook, proxy rule, and permission allow-list targets the consolidated MCP surface (`register`, `query`, `send`, `revoke`, `wait`, `ack`) with zero stale legacy tool-name matchers:
  - `plugins/antigravity/mcp_config.json` configures `register`, `query`, `send`, `revoke`, `wait`, and `ack` (preserving `background: always` and `timeoutSeconds: -1` on `wait`).
  - `plugins/claude/hooks/hooks.json`, `src/hooks/` (`mod.rs`, `claude/`, `antigravity/`), `src/cli/harness/hook/`, and `src/proxy/state.rs` match `wait` (and `register` / `query` / `send` / `revoke` / `ack`) and handle `CommandEnvelope` payloads including optional `caller_awareness`.
  - `plugins/opencode/agentelegraph.ts` invokes and intercepts `wait` cleanly.
  - `nix/harness-permissions.nix` replaces `sessions` / `list` entries with `query`, `messages`, `unread`, `ack`, and `activity`.
- `skills/agentelegraph/SKILL.md`, `README.md`, and `docs/cli-and-mcp.md` document:
  - The uniform `query` tool, `POST /query`, and `agentelegraph query` / `messages` / `unread` / `activity` commands.
  - Quoted-metadata `toolSummary` placeholder substitution in `skills/agentelegraph/SKILL.md` (`## Rendering broker output`), instructing callers to substitute `<placeholders>` with actual quoted field values and omit unset optional clauses.
  - Piggybacked `caller_awareness` footers (outbound-unread visibility before timeouts fire, plus mid-turn inbound unread counts) and their `config/defaults.yaml` knobs.
  - Explicit breaking-change migration table mapping legacy tools, HTTP routes, and CLI subcommands (`list_sessions` -> `query`, `send_message` -> `send`, `revoke_message` -> `revoke`, `wait_for_message` -> `wait`, `ack_message` -> `ack`, `GET /sessions` -> `POST /query`, `agentelegraph sessions|list` -> `agentelegraph query`).
- `agentelegraph preview` (`src/core/display/table.rs`) renders example `toolSummary` lines using the quoted-metadata templates, and MCP, preview, unit, integration, and `src/bin/mux_e2e/` multiplexer E2E suites pass end to end against the unified surface.

## Transition

- Update `plugins/antigravity/mcp_config.json`, `plugins/claude/hooks/hooks.json`, `plugins/opencode/agentelegraph.ts`, and `nix/harness-permissions.nix` to the consolidated tool and CLI names.
- Update `is_wait_for_message_tool_name` (to `is_wait_tool_name`) and all hook/proxy matchers and tests in `src/hooks/`, `src/cli/harness/hook/`, and `src/proxy/state.rs`.
- Update `skills/agentelegraph/SKILL.md`, `README.md`, `docs/cli-and-mcp.md`, `agentelegraph preview` (`src/core/display/table.rs`), MCP/preview tests, and `src/bin/mux_e2e/` E2E drivers and fixtures to use `query`, `send`, `revoke`, `wait`, `ack`, `POST /query`, and `agentelegraph query`.
- Run `cargo test --workspace`, `nix run .#mux-integration-test` (where applicable), and `nix flake check` to verify end-to-end parity across all harnesses.
