---
state: implemented
touches:
  - plugins/antigravity/hooks.json
  - plugins/antigravity/plugin.json
  - src/setup/mod.rs
  - flake.nix
observed-commit: 45ec482
---

# Antigravity hooks top-level naming

## Observed state

`plugins/antigravity/hooks.json` wraps all six lifecycle events (`SessionStart`, `PreInvocation`, `PostInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) under a Claude-style top-level `"hooks"` object, causing `agy plugin validate --strict` to warn that handlers load as one hook literally named `"hooks"`.

## Desired state

- `plugins/antigravity/hooks.json` places all six lifecycle events under a top-level named `"agentelegraph"` hook group (`{"agentelegraph": {"SessionStart": [...], ...}}`) matching Antigravity's plugin schema while keeping every matcher, command, and timeout unchanged.
- `src/setup/mod.rs` (`render_hooks_config` and `hooks_json_quotes_and_escapes_special_bin_paths`) and `flake.nix` (`antigravityPlugin.postPatch`) rewrite `"agentelegraph hook ..."` commands identically inside the `"agentelegraph"` group and validate the exact top-level key for Antigravity versus `"hooks"` for Claude Code.
- Optionally (per `_1-decisions.md`), `plugins/antigravity/plugin.json` includes a local `"logo"` asset if requested so `agy plugin validate --strict` emits zero notices.

### Check

- `agy plugin validate --strict plugins/antigravity` passes with zero `hooks.json` warnings.
- `cargo test` passes `src/setup/mod.rs` hook-rendering assertions for both Antigravity (`parsed["agentelegraph"]`) and Claude Code (`parsed["hooks"]`), and `nix flake check` builds `antigravity-plugin` and passes `check-plugin-proxy-wiring`.

## Transition

1. Rename the top-level key in `plugins/antigravity/hooks.json` from `"hooks"` to `"agentelegraph"` while preserving every event handler, matcher, command, and timeout verbatim.
2. Update `hooks_json_quotes_and_escapes_special_bin_paths` in `src/setup/mod.rs` to assert `parsed["agentelegraph"]` for `.gemini` paths and `parsed["hooks"]` for Claude paths (relying on `rewrite_hook_commands`'s recursive walk).
3. Verify `agy plugin validate --strict plugins/antigravity`, `cargo test`, and `nix flake check` (adding a logo asset and `plugin.json` `"logo"` field only if confirmed in `_1-decisions.md`).
