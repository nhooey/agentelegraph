---
state: implemented
needs:
  - stdio-mcp-reconnect-proxy
touches:
  - plugins/harnesses/antigravity/mcp_config.json
  - plugins/harnesses/claude/.mcp.json
  - plugins/harnesses/codex/.mcp.json
  - flake.nix
  - src/setup/mod.rs
  - src/bin/check_agy_workarounds/cli.rs
  - src/bin/check_agy_workarounds/probes.rs
  - src/bin/check_agy_workarounds/runtime.rs
  - src/bin/check_agy_workarounds/report.rs
  - skills/agentelegraph/SKILL.md
observed-commit: dfa6202
---

# Harness plugin wiring and Antigravity stdio background canary

## Observed state

`plugins/harnesses/antigravity/mcp_config.json`, `plugins/harnesses/claude/.mcp.json`, and `plugins/harnesses/codex/.mcp.json` point directly at `http://127.0.0.1:7337/mcp` over Streamable HTTP.
`plugins/harnesses/antigravity/mcp_config.json` relies on Antigravity-specific per-tool hints (`"timeoutSeconds": -1`, `"eager": true`, and `"wait_for_message": { "eager": true, "background": "always" }`), and it has not been verified whether Antigravity CLI honors those per-tool hints identically for `command` (stdio) servers.
`flake.nix` (`postPatch` in `claudePlugin`, `antigravityPlugin`, and `codexPlugin`) patches only `hooks.json` binary paths and does not substitute `agentelegraph` binary paths inside `mcp_config.json` / `.mcp.json`, while `src/setup/mod.rs` (`render_mcp_config`) rewrites only `"url"` fields.

## Desired state

- **Antigravity stdio tool-hint canary:**
  - `src/bin/check_agy_workarounds/` includes a dedicated `stdio-background-hints` check (runnable via `--check stdio-background-hints`) verifying against a throwaway local stdio server that bare `agy` honors `"eager": true`, `"background": "always"`, and `"timeoutSeconds": -1` on `command`-based `mcp_config.json` entries (and cleanly cancels or closes stdio stdin on `/exit`).
- **Plugin and packaging wiring for `agentelegraph mcp-proxy`:**
  - `plugins/harnesses/antigravity/mcp_config.json` (gated on confirming `stdio-background-hints`), `plugins/harnesses/claude/.mcp.json`, and `plugins/harnesses/codex/.mcp.json` launch `agentelegraph mcp-proxy` over stdio, forwarding custom host/port/mcp_path arguments when non-default.
  - `flake.nix` `postPatch` pins the Nix store executable `${agentelegraphBin}` in every plugin's `mcp_config.json` / `.mcp.json` alongside `hooks.json` so Nix-managed harness plugins never depend on ambient `PATH`.
  - `src/setup/mod.rs` renders both stdio proxy configs (embedding resolved `bin_path` and custom broker URL flags when non-default) and an explicit `--direct-http` escape hatch for environments that require direct Streamable HTTP URLs.
  - `skills/agentelegraph/SKILL.md` documents transparent reconnect handling and preserves fallback re-park instructions only when running without `mcp-proxy` or after `proxy.reconnect_timeout_seconds` expires.

## Transition

- Add the `stdio-background-hints` probe to `src/bin/check_agy_workarounds/` (`cli.rs`, `probes.rs`, `runtime.rs`, `report.rs`) and run it against the installed `agy` CLI before switching Antigravity's default transport.
- Update `plugins/harnesses/claude/.mcp.json`, `plugins/harnesses/codex/.mcp.json`, and (once `stdio-background-hints` passes) `plugins/harnesses/antigravity/mcp_config.json` to invoke `agentelegraph mcp-proxy`.
- Update `flake.nix` `postPatch` blocks and `src/setup/mod.rs` (`render_mcp_config` + optional `--direct-http` flag) to substitute the absolute `agentelegraph` binary path and non-default broker endpoint flags cleanly, plus update `nix/checks/` plugin evaluation checks if needed.
- Add unit tests in `src/setup/mod.rs` and `src/bin/check_agy_workarounds/` verifying rendered stdio proxy configs, custom `--port` / `--mcp-path` propagation, `--direct-http` fallback, and canary classification logic.
