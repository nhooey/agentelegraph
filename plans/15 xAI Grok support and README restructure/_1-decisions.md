# Decisions — xAI Grok support and README restructure

## Reuse and dependency verification

| Sub-capability | Tier | Pinned library / tool | Verified public API entry point |
| --- | --- | --- | --- |
| Non-destructive JSON MCP config merging (`opencode.json`, `claude_desktop_config.json`, `~/.cursor/mcp.json`) | 3 (Factor out shared unit over Tier 4 `serde_json 1`) | `serde_json 1` (already in `Cargo.toml`) + shared `src/setup/mod.rs` merger | `serde_json::from_str`, `serde_json::Map::entry`, `serde_json::to_string_pretty` |
| Locked `0o600` credential persistence and cross-harness lookup (`$XDG_STATE_HOME/agentelegraph/grok/`) | 2 (Existing local unit) | `src/hooks/state_store.rs` over `std::fs::File::lock` | `save_credential_in_dir`, `load_credential_in_dir`, `find_credential_across_dirs_by_session_id` |
| 6-tool `PreToolUse` argument and `session_secret` patching (`register`, `wait`, `send`, `revoke`, `ack`, `query`) | 2 (Existing local unit) | `src/hooks/patch.rs` and `src/hooks/mod.rs` | `McpToolKind::from_tool_name`, `compute_tool_input_patch`, `apply_tool_input_patch`, `matches_mcp_tool_name` |
| Loopback HTTP pre-registration and `SessionStart` / `PreToolUse` / `PostToolUse` hook shell | 3 (Factor out shared unit) | `src/hooks/lifecycle.rs` (factored from `src/hooks/claude/` over `BrokerClient`) | `BrokerClient::from_base_url`, `BrokerClient::register_session`, shared `pre_register_hook_session` |
| Percent-encoding `<cwd>` for `$GROK_HOME/sessions/<encoded-cwd>/<uuid>/summary.json` | 4 (Third-party, already in `Cargo.lock`) | `percent-encoding 2.3.2` (already transitive in `Cargo.lock`; declare direct dep in Phase 2) | `percent_encoding::utf8_percent_encode`, `percent_encoding::AsciiSet`, `percent_encoding::NON_ALPHANUMERIC` |
| Format-preserving `~/.grok/config.toml` merge (only if smoke gate requires TOML edits) | 4 (Third-party, already in `Cargo.lock`) | `toml_edit 0.25.21+spec-1.1.0` (already transitive in `Cargo.lock`; conditional on smoke gate) | `toml_edit::DocumentMut`, `DocumentMut::entry`, `toml_edit::Item::Table`, `toml_edit::value` |
| Headless idle bot wakeup for `grok` (`["grok", "--permission-mode", "dontAsk", "-p", "<prompt>"]`) | 1 (Native / built-in) | Existing `src/broker/wake.rs` + native `grok -p` | `sessions.identities.<id>.wake_command` in `config/defaults.yaml` (zero new Rust code) |
| Nix plugin packaging for `plugins/grok/` | 2 / 4 (Estate flake or `nixpkgs` derivation) | `github:nhooey/agent-plugins-nix` (`ac63959`, exports `claudePlugin`, `antigravityPlugin`, `codexPlugin`, `openCodePlugin`) or `nixpkgs` `pkgs.runCommand` | `pkgs.runCommand` + `substituteInPlace` (or `agent-plugins-nix.flakeModules.grokPlugin` once added upstream) |

### Explicit compromise disclosures

- **Conditional `toml_edit 0.25.21+spec-1.1.0` dependency:** `Cargo.lock` already pins `toml_edit`, and Phase 1 avoids adding it to `Cargo.toml` by shipping a declarative JSON plugin bundle (`plugins/grok/plugin.json` + `plugins/grok/mcp.json` using the `agent-plugins.org` v1.1.0 root layout).
  Only if `live-grok-binary-smoke-gate` proves `grok` ignores `~/.grok/plugins/agentelegraph/` without a `~/.grok/config.toml` entry will Phase 2 add `toml_edit` directly to `Cargo.toml` (never hand-editing TOML with regex or string splicing).
- **Direct `percent-encoding 2.3.2` plus directory fallback scan:** `grok-build` falls back to a short hashed slug plus `.cwd` marker when the percent-encoded `<cwd>` exceeds 255 bytes.
  Using already-pinned `percent-encoding` for O(1) direct lookup with a bounded fallback scan across `$GROK_HOME/sessions/*/<session-id>/summary.json` handles long paths and encoding edge cases cleanly without duplicating `grok-build`'s hash function.
- **No autonomous idle `listen` wakeup for xAI clients yet:** live research confirms neither `grok` CLI nor Agents Window exposes MCP Channels, background-always MCP calls, an in-process `promptAsync` API, or a standalone TUI/desktop IPC push API.
  Accepting bounded `wait` (6000s default in `grok`), `on-demand`, `send-only`, and headless `wake_command` keeps `agentelegraph` free of brittle UI automation or terminal keystroke injection.

## `agent-plugins.org` v1.1.0 layout for `plugins/grok/` and `McpConfigSchema` dialect

- **Decision:** Ship `plugins/grok/` in the portable `agent-plugins.org` v1.1.0 root layout (`plugins/grok/plugin.json` and `plugins/grok/mcp.json`, installed under `~/.grok/plugins/agentelegraph/` alongside `skills/agentelegraph/SKILL.md`), and parameterize `HarnessSetupKind::PluginBundle` and `render_mcp_config()` with an explicit `McpConfigSchema` enum (`LegacyClaude`, `Antigravity`, `AgentPluginsV1`).
- **Drivers:** Using the explicit `McpConfigSchema` dialect preserves byte-identical rendering for existing Claude, Codex (`LegacyClaude`), and Antigravity (`Antigravity`) configs while ensuring `AgentPluginsV1` keeps `"$schema"` and writes `"type": "stdio"` on `StdioProxy` and `"type": "streamable-http"` on `DirectHttp` without stale keys.
  Keeping root `plugin.json` and `mcp.json` aligns new harness plugins with the portable `agent-plugins.org` v1.1.0 schema and avoids inventing another dot-prefixed vendor manifest directory before live binary verification.

### Alternatives Considered

- **Ship `.grok-plugin/plugin.json` and `.mcp.json` mirroring Claude Code:** Rejected because `agent-plugins.org` v1.1.0 standardizes root `plugin.json` and `mcp.json` with explicit `"$schema"` and transport `"type"` fields; `live-grok-binary-smoke-gate` will still confirm whether `grok` requires any manifest path or `hooks.json` vs. `hooks/hooks.json` adjustment.
- **Infer MCP JSON dialect implicitly from server key names inside `render_mcp_config()`:** Rejected because Claude, Codex, and Grok all use the `"agentelegraph"` server key while expecting different `"type"` and `"$schema"` contracts.

## Prefactoring before adding a fifth harness

- **Decision:** Land behavior-preserving preparatory refactorings in `01 Prefactoring` (and `02 Extract shared lifecycle hook helpers` ahead of Phase 2 hooks) as dedicated commits/PRs before adding xAI feature code.
- **Drivers:** `src/setup/mod.rs` takes hardcoded positional `existing_*` parameters per JSON client, `src/hooks/state_store.rs` and `src/cli/broker/credentials.rs` hardcode `[Harness; 4]` and four per-harness struct fields, `src/launch/mod.rs` hardcodes `should_scrub_codex_thread_id` and `codex_pre_registered`, and `src/hooks/claude/` couples reusable loopback pre-registration and 6-tool `PreToolUse` orchestration to Claude JSONL parsing.
  Fixing those seams first makes adding `Grok` and `AgentsWindow` (and any future harness) small, declarative, and free of copy-paste drift.

### Alternatives Considered

- **Add a 5th branch everywhere directly and clean up later:** Rejected because adding a 5th positional parameter to `plan_setup`, a 5th field to `CredentialResolutionContext`, a copy of `pre_register_codex_session`, and a copy of `src/hooks/claude/` compounds duplication across six modules and makes test maintenance harder on every subsequent harness.
- **Big-bang plugin abstraction rewrite across all four existing harnesses before adding xAI:** Rejected because `HarnessAdapter` already centralizes most dispatch; scoping prefactoring strictly to the setup, launch/credential, and lifecycle-hook seams touched by xAI preserves velocity and keeps diffs reviewable.

## README restructure sequencing and vendor × surface grouping

- **Decision:** Restructure `README.md` and `docs/harnesses.md` right after Phase 1 xAI support lands (`02 xAI Grok MVP and Agents Window`), opening with a crisp "Why `agentelegraph`?" section, a single capabilities table grouped by **Vendor** (Anthropic, Google, OpenAI, OpenCode, xAI) and **Surface** (CLI vs. Desktop), and an explicit **Boundaries** section explaining Tailscale/WireGuard/SSH for cross-machine and over-the-internet use, no UI automation for idle wakeups, and why cloud-VM/remote-HTTPS apps (`ChatGPT.app`, `Grok Bot`) sit outside the local-broker perimeter.
- **Drivers:** First-time readers need to know within one screen what problem `agentelegraph` solves compared to vendor-locked subagents or tmux scraping, whether their specific CLI or desktop app supports idle wakeup versus `on-demand`/`wake_command`, and how to safely connect machines over the internet using Tailscale without searching `docs/networking.md` first.
  Sequencing the doc restructure after Phase 1 guarantees `README.md` reflects shipped code rather than unimplemented claims, with Phase 2 updating only the Grok hooks/title-sync cell once landed.

### Alternatives Considered

- **Keep CLI and Desktop in separate prose paragraphs and defer the matrix to `docs/harnesses.md`:** Rejected because users frequently evaluate desktop apps (`Claude Desktop`, `Codex Desktop`, `Antigravity.app`, `Agents Window`) alongside CLIs and need the vendor-grouped matrix and boundaries front-and-center in `README.md`.
- **Restructure `README.md` before Phase 1 lands and mark xAI as "coming soon":** Rejected because tracked repo documentation must describe timeless current state rather than roadmap promises.

## Live grok binary schema verification

- **Status:** Open (blocks `live-grok-binary-smoke-gate` and downstream Phase 2 leaves `03` and `04`).
- **Recommended default:** Install the official `grok` binary (`curl -fsSL https://x.ai/cli/install.sh | bash` or `npm install -g @xai-official/grok`) and run the 6-point smoke checklist recorded in `01 Live grok binary smoke gate.md` before implementing `src/hooks/grok/` or `nix/harness-permissions.nix` rules.

### Alternatives Considered

- **Implement Phase 2 hooks and permissions blindly from web docs:** Rejected because secondary sources disagree on camelCase (`toolName`) vs. snake_case (`tool_name`) hook payloads, exact MCP matcher syntax (`agentelegraph__*` vs. `MCPTool`), `PostToolUse` `systemMessage` TUI rendering, `[plugins]` auto-load trust requirements, and `[permission]` TOML array shapes.

## Nix plugin packaging for Grok

- **Status:** Open (blocks `grok-nix-permissions-packaging-and-e2e`).
- **Recommended default:** Export `packages.<system>.grok-plugin` directly in `flake.nix` using `pkgs.runCommand` (mirroring `codexPlugin`/`claudePlugin` layout and `substituteInPlace` binary rewriting) so `agentelegraph` does not block on a cross-repo `agent-plugins-nix` release, and migrate to `agent-plugins-nix.flakeModules.grokPlugin` once added upstream.

### Alternatives Considered

- **Block `grok-plugin` packaging until `github:nhooey/agent-plugins-nix` ships a `grokPlugin` flake module:** Rejected as default because `agent-plugins-nix` lives in a separate repository and a 15-line `pkgs.runCommand` derivation keeps `flake.nix` self-contained and immediately testable via `nix flake check`.

## Agents Window setup target naming and shared config

- **Status:** Open (blocks `agents-window-desktop-setup`).
- **Recommended default:** Add `SetupClient::AgentsWindow` exposed as `--clients agents-window` (with CLI alias `grok-desktop`) merging `mcpServers.agentelegraph_broker` into `~/.cursor/mcp.json` when `~/.cursor/` already exists, and document clearly that Cursor and Agents Window share `~/.cursor/mcp.json`.

### Alternatives Considered

- **Name the setup client `--clients cursor`:** Rejected as primary name because xAI's official product name is Agents Window (under Grok Build), while keeping `~/.cursor/mcp.json` documented transparently so Cursor users understand the shared config file.
- **Skip Agents Window in `agentelegraph setup` and document manual JSON edits only:** Rejected because the prefactored data-driven JSON MCP merger makes automated non-destructive `~/.cursor/mcp.json` installation trivial, idempotent, and `/nix/store`-symlink safe.
