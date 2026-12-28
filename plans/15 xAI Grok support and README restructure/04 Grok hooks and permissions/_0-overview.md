---
state: proposed
needs:
  - live-grok-binary-smoke-gate
  - extract-shared-lifecycle-hook-helpers
  - grok-lifecycle-hooks-and-title-parity
  - grok-nix-permissions-packaging-and-e2e
---

# Grok hooks and permissions

Promote Grok Build CLI from Day-1 MVP to full hook-driven session parity, title enforcement (`summary.json`), Nix permission allow-lists, flake plugin packaging, and live E2E verification after clearing the live `grok` binary smoke gate.

## Desired state

- Shared lifecycle hook helpers (`src/hooks/lifecycle.rs`) eliminate duplication between Claude Code and Grok hook modules.
- `src/hooks/grok/` and `plugins/grok/hooks/hooks.json` enforce `/rename` title parity via `$GROK_HOME/sessions/<encoded-cwd>/<uuid>/summary.json`, pre-register sessions over loopback HTTP on `SessionStart`, patch all six compact MCP tools on `PreToolUse`, and cache `session_secret` + `updates.jsonl` metadata on `PostToolUse`.
- `nix/harness-permissions.nix` exports `grok.allow`, `flake.nix` exports `packages.<system>.grok-plugin`, and `mux_e2e` / `live_agents_test` cover `grok` cleanly.

### Check

- `live-grok-binary-smoke-gate` records empirical observations from a real `grok` binary before Phase 2 implementation begins.
- Unit tests verify shared lifecycle helpers, Grok dual-case payload parsing, `summary.json` lookup (short percent-encoded and >255-byte fallback paths), 6-tool patching, and `nix flake check` evaluates `grok-plugin` and `harnessPermissions.grok.allow`.

## Scope boundaries

### Non-Goals

- Autonomous zero-LLM idle `listen` wakeup in `grok` (blocked on upstream xAI push/background-MCP primitives).
- Adding `grok` itself as a `nixpkgs` dependency in the default `nix run .#integration-test` app.

## Leaf split

- `01 Live grok binary smoke gate.md`: human/live-binary verification gate capturing exact hook, plugin, `summary.json`, and permission schemas from an installed `grok` binary.
- `02 Extract shared lifecycle hook helpers.md`: behavior-preserving refactoring extracting reusable loopback pre-registration, 6-tool `PreToolUse`, and `PostToolUse` secret caching out of `src/hooks/claude/` into `src/hooks/lifecycle.rs`.
- `03 Grok lifecycle hooks and title parity.md`: implement `src/hooks/grok/`, `plugins/grok/hooks/hooks.json`, `HookCommand::Grok*`, and (only if required by the gate) `toml_edit` `~/.grok/config.toml` registration.
- `04 Grok Nix permissions packaging and E2E.md`: add `grok.allow` in `nix/harness-permissions.nix`, `packages.<system>.grok-plugin` in `flake.nix`, `mux_e2e`/`live_agents_test` validation, and Phase 2 doc updates.
