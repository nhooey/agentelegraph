# Decisions — xAI Grok support and README restructure

## Reuse and dependency verification

| Sub-capability | Tier | Pinned library / tool | Verified public API entry point |
| --- | --- | --- | --- |
| Non-destructive JSON MCP config merging (`opencode.json`, `claude_desktop_config.json`, `~/.cursor/mcp.json`) | 3 (Factor out shared unit over Tier 1 `encoding/json`) | Go stdlib `encoding/json` + shared `internal/setup/setup.go` merger | `json.Unmarshal`, `json.MarshalIndent`, `setup.MergeMCPServersJSON` |
| Locked `0o600` credential persistence and cross-harness lookup (`$XDG_STATE_HOME/agentelegraph/grok/`) | 2 (Existing local unit) | `internal/client/state_store.go` over `syscall.Flock` | `SaveCredentialInDir`, `LoadCredentialInDir`, `FindCredentialAcrossDirsBySessionID` |
| 6-tool `PreToolUse` argument and `session_secret` patching (`register`, `wait`, `send`, `revoke`, `ack`, `query`) | 2 (Existing local unit) | `internal/hooks/patch.go` and `internal/hooks/hooks.go` | `ParseMCPToolKind`, `ComputeToolInputPatch`, `ApplyToolInputPatch`, `MatchesMCPToolName` |
| Loopback HTTP pre-registration and `SessionStart` / `PreToolUse` / `PostToolUse` hook shell | 3 (Factor out shared unit) | `internal/hooks/lifecycle.go` (factored from `internal/hooks/claude.go` over `client.BrokerClient`) | `client.FromBaseURL`, `BrokerClient.RegisterSession`, `hooks.PreRegisterHookSession` |
| Percent-encoding `<cwd>` for `$GROK_HOME/sessions/<encoded-cwd>/<uuid>/summary.json` | 1 (Native / built-in) | Go stdlib `net/url` | `url.PathEscape` |
| Format-preserving `~/.grok/config.toml` merge (`[plugins].enabled`) | 4 (Third-party, confirmed required by smoke gate) | Go TOML library added to `go.mod` in `04/03` | Structured TOML parse/edit/encode API (never regex or string splicing) |
| Headless idle bot wakeup for `grok` (`["grok", "--permission-mode", "dontAsk", "-p", "<prompt>"]`) | 1 (Native / built-in) | Existing `internal/broker/wake.go` + native `grok -p` | `sessions.identities.<id>.wake_command` in `config/defaults.yaml` (zero new Go code) |
| Nix plugin packaging for `plugins/grok/` | 2 / 4 (Estate flake or `nixpkgs` derivation) | `github:nhooey/agent-plugins-nix` (`ac63959`, exports `claudePlugin`, `antigravityPlugin`, `codexPlugin`, `openCodePlugin`) or `nixpkgs` `pkgs.runCommand` | `pkgs.runCommand` + `substituteInPlace` (or `agent-plugins-nix.flakeModules.grokPlugin` once added upstream) |

### Explicit compromise disclosures

- **Required Go TOML dependency for `[plugins].enabled`:** Phase 1 avoided adding a TOML editing dependency to `go.mod` by shipping a declarative JSON plugin bundle (`plugins/grok/plugin.json` + `plugins/grok/mcp.json`).
  `live-grok-binary-smoke-gate` proved empirically against `grok 2.0.31` that plugins dropped into `~/.grok/plugins/agentelegraph/` are auto-trusted (`"trusted": true`) but stay disabled (`"enabled": false`) until `"agentelegraph"` is listed under `[plugins].enabled` in `~/.grok/config.toml`, so Phase 2 adds a structured Go TOML library to `go.mod` for non-destructive `[plugins].enabled` merging (never hand-editing TOML with regex or string splicing).
- **Stdlib `net/url` percent-encoding plus directory fallback scan:** `grok-build` falls back to a short hashed slug plus `.cwd` marker when the percent-encoded `<cwd>` exceeds 255 bytes.
  Using Go stdlib `net/url` (`url.PathEscape`) for O(1) direct lookup with a bounded fallback scan across `$GROK_HOME/sessions/*/<session-id>/summary.json` handles long paths and encoding edge cases cleanly without duplicating `grok-build`'s hash function.
- **No autonomous idle `listen` wakeup for xAI clients yet:** live research confirms neither `grok` CLI nor Agents Window exposes MCP Channels, background-always MCP calls, an in-process `promptAsync` API, or a standalone TUI/desktop IPC push API.
  Accepting bounded `wait` (6000s default in `grok`), `on-demand`, `send-only`, and headless `wake_command` keeps `agentelegraph` free of brittle UI automation or terminal keystroke injection.

## `agent-plugins.org` v1.1.0 layout for `plugins/grok/` and `McpConfigSchema` dialect

- **Decision:** Ship `plugins/grok/` in the portable `agent-plugins.org` v1.1.0 root layout (`plugins/grok/plugin.json` and `plugins/grok/mcp.json`, installed under `~/.grok/plugins/agentelegraph/` alongside `skills/agentelegraph/SKILL.md`), and parameterize `harness.SetupLayoutPluginBundle` and MCP config rendering with an explicit `harness.McpConfigSchema` (`McpConfigSchemaLegacyClaude`, `McpConfigSchemaAntigravity`, `McpConfigSchemaAgentPluginsV1`).
- **Drivers:** Using the explicit `harness.McpConfigSchema` dialect preserves byte-identical rendering for existing Claude, Codex (`McpConfigSchemaLegacyClaude`), and Antigravity (`McpConfigSchemaAntigravity`) configs while ensuring `McpConfigSchemaAgentPluginsV1` keeps `"$schema"` and writes `"type": "stdio"` on `MCPTransportStdioProxy` and `"type": "streamable-http"` on `MCPTransportDirectHTTP` without stale keys.
  Keeping root `plugin.json` and `mcp.json` aligns new harness plugins with the portable `agent-plugins.org` v1.1.0 schema and avoids inventing another dot-prefixed vendor manifest directory before live binary verification.

### Alternatives Considered

- **Ship `.grok-plugin/plugin.json` and `.mcp.json` mirroring Claude Code:** Rejected because `agent-plugins.org` v1.1.0 standardizes root `plugin.json` and `mcp.json` with explicit `"$schema"` and transport `"type"` fields, and `live-grok-binary-smoke-gate` confirmed `grok 2.0.31` loads root `mcp.json` and `hooks.json` when declared in `plugin.json`.
- **Infer MCP JSON dialect implicitly from server key names during MCP config rendering:** Rejected because Claude, Codex, and Grok all use the `"agentelegraph"` server key while expecting different `"type"` and `"$schema"` contracts.

## Prefactoring before adding a fifth harness

- **Decision:** Land behavior-preserving preparatory refactorings in `01 Prefactoring` (and `02 Extract shared lifecycle hook helpers` ahead of Phase 2 hooks) as dedicated commits/PRs before adding xAI feature code.
- **Drivers:** Setup originally took hardcoded positional `existing_*` parameters per JSON client, state-store and CLI credential lookup hardcoded fixed four-harness lists and four per-harness struct fields, launch hardcoded Codex-only scrubbing and pre-registration, and Claude hooks coupled reusable loopback pre-registration and 6-tool `PreToolUse` orchestration to Claude JSONL parsing.
  Factoring those seams into `internal/setup/setup.go`, `internal/client/state_store.go`, `internal/client/credentials.go`, `internal/launch/launch.go`, and `internal/hooks/lifecycle.go` makes adding `harness.HarnessGrok` and `setup.ClientAgentsWindow` (and any future harness) small, declarative, and free of copy-paste drift.

### Alternatives Considered

- **Add a 5th branch everywhere directly and clean up later:** Rejected because adding a 5th positional parameter to setup planning, a 5th field to credential resolution, a duplicate launch pre-registration path, and a copy of `internal/hooks/claude.go` compounds duplication across packages and makes test maintenance harder on every subsequent harness.
- **Big-bang plugin abstraction rewrite across all four existing harnesses before adding xAI:** Rejected because `harness.Adapter` already centralizes most dispatch; scoping prefactoring strictly to the setup, launch/credential, and lifecycle-hook seams touched by xAI preserves velocity and keeps diffs reviewable.

## README restructure sequencing and vendor × surface grouping

- **Decision:** Restructure `README.md` and `docs/harnesses.md` right after Phase 1 xAI support lands (`02 xAI Grok MVP and Agents Window`), opening with a crisp "Why `agentelegraph`?" section, a single capabilities table grouped by **Vendor** (Anthropic, Google, OpenAI, OpenCode, xAI) and **Surface** (CLI vs. Desktop), and an explicit **Boundaries** section explaining Tailscale/WireGuard/SSH for cross-machine and over-the-internet use, no UI automation for idle wakeups, and why cloud-VM/remote-HTTPS apps (`ChatGPT.app`, `Grok Bot`) sit outside the local-broker perimeter.
- **Drivers:** First-time readers need to know within one screen what problem `agentelegraph` solves compared to vendor-locked subagents or tmux scraping, whether their specific CLI or desktop app supports idle wakeup versus `on-demand`/`wake_command`, and how to safely connect machines over the internet using Tailscale without searching `docs/networking.md` first.
  Sequencing the doc restructure after Phase 1 guarantees `README.md` reflects shipped code rather than unimplemented claims, with Phase 2 updating only the Grok hooks/title-sync cell once landed.

### Alternatives Considered

- **Keep CLI and Desktop in separate prose paragraphs and defer the matrix to `docs/harnesses.md`:** Rejected because users frequently evaluate desktop apps (`Claude Desktop`, `Codex Desktop`, `Antigravity.app`, `Agents Window`) alongside CLIs and need the vendor-grouped matrix and boundaries front-and-center in `README.md`.
- **Restructure `README.md` before Phase 1 lands and mark xAI as "coming soon":** Rejected because tracked repo documentation must describe timeless current state rather than roadmap promises.

## Live grok binary schema verification

- **Status:** Settled (verified against `grok 2.0.31 (6601fc1d2a9d, public 1.0.122) [unified]` via isolated `GROK_HOME` offline `grok plugin validate`, `grok plugin install`, `grok inspect --json`, and bundled `2.0.31` user guides).
- **Verified empirical findings across all six smoke-gate contracts:**
  - **1. Hook stdin/stdout schema and `hooks.json` format:**
    - Stdin sends camelCase keys alongside Claude's snake_case top-level aliases (`sessionId` / `session_id`, `toolName` / `tool_name`, `toolInput` / `tool_input`, `toolResult` / `tool_response`, `toolUseId` / `tool_use_id`, `permissionMode` / `permission_mode`, `transcript_path`, `cwd`, `workspaceRoot`).
    - `hookEventName` carries Grok's snake_case name (`"pre_tool_use"`) while `hook_event_name` carries Claude's PascalCase name (`"PreToolUse"`).
    - MCP tool names use `<server>__<tool>` (`agentelegraph__register`) with no `mcp__` prefix; matchers accept both native `agentelegraph__.*` and Claude-style `mcp__agentelegraph__.*`.
    - `PreToolUse` stdout accepts Claude Code's exact envelope (`{"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow", "updatedInput": {...}}}` and `{"decision": "deny", "reason": "..."}`), so `harness.HarnessGrok` reuses `harness.PreToolUseHookSchemaClaudeCode` directly with zero new schema enums.
    - Plugin hook files use Claude-style `{"hooks": { "<Event>": [{ "matcher": "...", "hooks": [{ "type": "command", "command": "agentelegraph", "args": ["hook", "grok-..."] }] }] }}` (`args` array runs without a shell), loaded from root `./hooks.json` when `"hooks": "./hooks.json"` is declared in `plugin.json`.
  - **2. `PostToolUse` TUI rendering:**
    - `PostToolUse` stdout supports `decision: "block"` + `reason`, `hookSpecificOutput.additionalContext`, `updatedToolOutput` / `updatedMCPToolOutput`, and `continue: false` + `stopReason`; `systemMessage` is read on observe-only events (`SessionStart`, `Notification`) and warnings rather than rendering inline Markdown cards on `PostToolUse`.
    - `harness.HarnessGrok` therefore keeps `display.DisplayCapabilitySkillEcho`, while `PostToolUse` still caches `0o600` credentials via `EvaluateStandardPostRegister`.
  - **3. Plugin bundle auto-discovery and trust:**
    - Live `grok inspect --json` against an isolated `$GROK_HOME/plugins/agentelegraph/` directory without `config.toml` returned `"enabled": false, "trusted": true, "provides": { "skills": 1, "agents": 0, "hooks": false, "mcpServers": 0 }`.
    - Without explicit manifest overrides, `grok 2.0.31` scans `.mcp.json` and `hooks/hooks.json` by default; declaring `"mcpServers": "./mcp.json"` and `"hooks": "./hooks.json"` in `plugins/grok/plugin.json` keeps the portable root layout and passes both `grok plugin validate` (`components: ..., hooks, MCP servers`) and `grok inspect --json` (`"enabled": true, "trusted": true, "provides": { "skills": 1, "agents": 0, "hooks": true, "mcpServers": 1 }`) once `[plugins]\nenabled = ["agentelegraph"]` is present in `$GROK_HOME/config.toml`.
  - **4. Session `summary.json` layout:**
    - Sessions are stored at `$GROK_HOME/sessions/<encoded-cwd>/<session-id>/` with `summary.json` and `updates.jsonl`, where `<encoded-cwd>` is URL-encoded working directory (`net/url`) and falls back to a slug + hash plus a `.cwd` marker file when the encoded name exceeds 255 bytes.
    - `summary.json` fields include `info` (session ID and working directory), `session_summary`, `generated_title`, `title_is_manual` (boolean set by `/rename` / `/title`), `created_at`, `updated_at`, `num_messages`, `num_chat_messages`, `current_model_id`, `parent_session_id`, `agent_name`, `last_turn_summary`, and `last_recap`.
  - **5. Permission rule schema:**
    - Native `[permission]` in `~/.grok/config.toml` (and `.grok/config.toml`) accepts `allow = [...]` string arrays using `MCPTool(agentelegraph__*)` for MCP tools and `Bash(agentelegraph <subcmd> *)` for broker CLI subcommands.
    - Live `grok inspect --json` with `allow = ["MCPTool(agentelegraph__*)", "Bash(agentelegraph query *)", "Bash(agentelegraph send *)", "Bash(agentelegraph wait *)"]` returned `"loaded": 4, "skipped": []`.
  - **6. Bash subprocess env propagation:**
    - The hook runner always injects `GROK_SESSION_ID` (alongside `GROK_HOOK_EVENT`, `GROK_HOOK_NAME`, `GROK_WORKSPACE_ROOT`, `CLAUDE_PROJECT_DIR`, `GROK_PLUGIN_ROOT`, `GROK_PLUGIN_DATA`) into every hook process.
    - `grok 2.0.31` does not document exporting `GROK_SESSION_ID` into interactive `run_terminal_command` (Bash tool) subprocesses, so hooks key on `GROK_SESSION_ID` / stdin `sessionId`, while interactive Bash CLI commands resolve credentials via explicit `--from` / `FindCredentialAcrossDirsBySessionID` (and still honor `GROK_SESSION_ID` if present).

### Alternatives Considered

- **Implement Phase 2 hooks and permissions blindly from web docs:** Rejected because secondary sources disagreed on camelCase vs. snake_case hook payloads, root `mcp.json`/`hooks.json` auto-discovery, `[plugins].enabled` opt-in, and `[permission]` TOML shapes; running the smoke gate caught the `[plugins].enabled` and `plugin.json` manifest override requirements before writing code.

## Nix plugin packaging for Grok

- **Status:** Open (blocks `grok-nix-permissions-packaging-and-e2e`).
- **Recommended default:** Export `packages.<system>.grok-plugin` directly in `flake.nix` using `pkgs.runCommand` (mirroring `codexPlugin`/`claudePlugin` layout and `substituteInPlace` binary rewriting) so `agentelegraph` does not block on a cross-repo `agent-plugins-nix` release, and migrate to `agent-plugins-nix.flakeModules.grokPlugin` once added upstream.

### Alternatives Considered

- **Block `grok-plugin` packaging until `github:nhooey/agent-plugins-nix` ships a `grokPlugin` flake module:** Rejected as default because `agent-plugins-nix` lives in a separate repository and a 15-line `pkgs.runCommand` derivation keeps `flake.nix` self-contained and immediately testable via `nix flake check`.

## Agents Window setup target naming and shared config

- **Status:** Settled (implemented in `agents-window-desktop-setup`).
- **Decision:** Add `setup.ClientAgentsWindow` exposed as `--clients agents-window` (with CLI alias `grok-desktop`) merging `mcpServers.agentelegraph_broker` into `~/.cursor/mcp.json` when `~/.cursor/` already exists, and document clearly that Cursor and Agents Window share `~/.cursor/mcp.json`.

### Alternatives Considered

- **Name the setup client `--clients cursor`:** Rejected as primary name because xAI's official product name is Agents Window (under Grok Build), while keeping `~/.cursor/mcp.json` documented transparently so Cursor users understand the shared config file.
- **Skip Agents Window in `agentelegraph setup` and document manual JSON edits only:** Rejected because the prefactored data-driven JSON MCP merger makes automated non-destructive `~/.cursor/mcp.json` installation trivial, idempotent, and `/nix/store`-symlink safe.
