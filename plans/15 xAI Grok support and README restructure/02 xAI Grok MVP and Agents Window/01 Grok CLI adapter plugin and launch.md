---
state: implemented
needs:
  - data-driven-setup-and-client-registry
  - harness-adapter-launch-and-credential-seams
touches:
  - src/core/env.rs
  - src/core/harness/mod.rs
  - src/core/harness/grok.rs
  - src/core/harness/tests.rs
  - src/core/model/session.rs
  - src/core/model/tests.rs
  - src/setup/mod.rs
  - src/cli/args.rs
  - src/cli/harness/launch/mod.rs
  - src/cli/broker/credentials.rs
  - src/bin/live_agents_test/main.rs
  - src/bin/mux_e2e/reconcile/config.rs
  - plugins/grok/plugin.json
  - plugins/grok/mcp.json
  - skills/agentelegraph/SKILL.md
  - docs/multi-bot-workflows.md
observed-commit: d50c901
---

# Grok CLI adapter plugin and launch

## Observed state

`Harness` recognizes only `Antigravity`, `ClaudeCode`, `Codex`, and `OpenCode`, with no `GROK_SESSION_ID` / `GROK_HOME` env constants, no embedded `plugins/grok/` bundle, no `agentelegraph launch grok` or `setup --clients grok` support, and no `grok -p` recipe in `SKILL.md` or `docs/multi-bot-workflows.md`.

## Desired state

- `Harness::Grok` and `GrokAdapter` (`src/core/harness/grok.rs`) register canonical vendor label `"grok"`, binary `"grok"`, aliases `["grok", "grok-cli", "grok-build", "xai"]`, `DisplayCapability::SkillEcho`, `supports_continue_resume() -> Ok(())`, `state_subdir() -> "grok"`, `ambient_session_id_env_var() -> Some(ENV_GROK_SESSION_ID)`, `fresh_launch_scrub_env_vars() -> &[ENV_GROK_SESSION_ID]`, and `supports_launch_pre_register() -> true`.
- `ENV_GROK_SESSION_ID` and `ENV_GROK_HOME` live in `src/core/env.rs`, with `ENV_GROK_SESSION_ID` included in `AGENT_CONTEXT_ENV_VARS` and `SCRUBBED_ROLE_ENV_VARS` so `wake_command` and `mux_e2e` isolate child processes cleanly.
- Standalone tracked files `plugins/grok/plugin.json` and `plugins/grok/mcp.json` follow the `agent-plugins.org` v1.1.0 root layout, are embedded in `GrokAdapter` (alongside `SHARED_SKILL_MD`), and are installed under `~/.grok/plugins/agentelegraph/` by `agentelegraph setup --clients grok` using an explicit `McpConfigSchema` dialect enum (`LegacyClaude`, `Antigravity`, `AgentPluginsV1`) in both default `mcp-proxy` (`"type": "stdio"`) and `--direct-http` (`"type": "streamable-http"`) modes without changing existing Claude, Codex, or Antigravity output.
- `agentelegraph launch grok` scrubs inherited `GROK_SESSION_ID` on fresh launches, pre-registers over loopback HTTP when `launch.hook_pre_register` is enabled, appends the initial register prompt or pre-registered `listen` hint as a positional argument (`grok "<prompt>"`), and preserves resumed titles on `-c`/`--continue`/`-r`/`--resume`.
- `agentelegraph-live-test` accepts opt-in `--agents grok,...` using `grok [--continue] --yolo --output-format plain -p <prompt>` (leaving the default 4-agent Nix ring unchanged until `grok` is in `nixpkgs`), `skills/agentelegraph/SKILL.md` documents Grok `listen` bounded-`wait` rules (6000s default timeout), and `docs/multi-bot-workflows.md` includes a `wake_command` example for `["grok", "--permission-mode", "dontAsk", "-p", "..."]`.

### Check

- `src/core/harness/tests.rs` and `src/core/model/tests.rs` verify `Harness::Grok` alias parsing, `ClientVendor::parse`, embedded `plugins/grok/{plugin.json,mcp.json}` assets, `supports_continue_resume().is_ok()`, and `GrokAdapter` headless/`mux_e2e` invocation plans.
- `src/setup/mod.rs`, `src/cli/harness/launch/mod.rs`, and `src/cli/broker/credentials.rs` unit tests verify `McpConfigSchema::AgentPluginsV1` rendering and `setup --clients grok` (stdio proxy and `--direct-http`), `launch grok --dry-run` (fresh, resumed, pre-registered), `GROK_SESSION_ID` scrubbing, and `$XDG_STATE_HOME/agentelegraph/grok/` credential resolution.
- `cargo test` and `cargo clippy --all-targets` pass with zero warnings.

## Transition

1. Add `ENV_GROK_SESSION_ID` and `ENV_GROK_HOME` to `src/core/env.rs` and include `ENV_GROK_SESSION_ID` in `SCRUBBED_ROLE_ENV_VARS` and `AGENT_CONTEXT_ENV_VARS`.
2. Create standalone `plugins/grok/plugin.json` and `plugins/grok/mcp.json` using the `agent-plugins.org` v1.1.0 root layout and add `McpConfigSchema` (`LegacyClaude`, `Antigravity`, `AgentPluginsV1`) to `HarnessSetupKind::PluginBundle` and `render_mcp_config()`.
3. Implement `GrokAdapter` in `src/core/harness/grok.rs`, add `Harness::Grok` to `src/core/harness/mod.rs`, and wire `HarnessArg::Grok`, `SetupClientArg::Grok`, `ClientVendor` schema description, and `live_agents_test`'s `HarnessArg::Grok`.
4. Update `skills/agentelegraph/SKILL.md` and `docs/multi-bot-workflows.md` with Grok `listen` (bounded `wait`) and headless `wake_command` guidance, then add unit tests across harness, setup, launch, and credential modules.
