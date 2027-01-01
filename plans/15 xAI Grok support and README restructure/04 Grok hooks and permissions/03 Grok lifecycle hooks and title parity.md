---
state: implemented
needs:
  - live-grok-binary-smoke-gate
  - extract-shared-lifecycle-hook-helpers
  - grok-cli-adapter-plugin-and-launch
touches:
  - go.mod
  - internal/core/harness/harness.go
  - internal/hooks/hooks.go
  - internal/hooks/grok.go
  - internal/cli/hook_cmds.go
  - internal/setup/setup.go
  - plugins/grok/plugin.json
  - plugins/grok/hooks.json
observed-commit: c5854c7
---

# Grok lifecycle hooks and title parity

## Observed state

Phase 1 Grok support relies on pre-exec launch pre-registration and `display.DisplayCapabilitySkillEcho` without native `SessionStart`, `UserPromptSubmit`, `PreToolUse`, or `PostToolUse` hooks or `$GROK_HOME/sessions/.../summary.json` title parity enforcement.

## Desired state

- `internal/hooks/grok.go` delegates core pre-registration, 6-tool patching, and secret caching to `internal/hooks/lifecycle.go` while owning Grok-specific concerns:
  - Dual camelCase/snake_case payload unmarshaling matching the verified smoke-gate stdin schema.
  - O(1) native session title lookup from `$GROK_HOME/sessions/<encoded-cwd>/<session-id>/summary.json` using Go stdlib `net/url` (`url.PathEscape`) with a bounded fallback scan across `$GROK_HOME/sessions/*/<session-id>/summary.json` for >255-byte hashed `<cwd>` folders.
  - Automatic injection of `conversation_id` (`GROK_SESSION_ID` / payload session ID) and `metadata.transcript_path` (`updates.jsonl`) plus safe `tmux_pane` metadata on `register`.
  - Verified `PreToolUse` stdout envelope reusing `harness.PreToolUseHookSchemaClaudeCode` (`hookSpecificOutput.updatedInput` and `decision: "deny"`) while keeping `display.DisplayCapabilitySkillEcho` (since `grok 2.0.31` `PostToolUse` does not render `systemMessage` as an inline Markdown card).
- Standalone `plugins/grok/hooks.json` uses Grok's verified Claude-compatible `{"hooks": {...}}` format (`matcher: "agentelegraph__.*"`, `args: ["hook", "grok-..."]`) wired from `plugins/grok/plugin.json` (`"mcpServers": "./mcp.json"`, `"hooks": "./hooks.json"`), embedded in the `harness.HarnessGrok` adapter, and installed by `agentelegraph setup --clients grok` alongside a non-destructive structured TOML merge ensuring `"agentelegraph"` is in `[plugins].enabled` in `~/.grok/config.toml`.
- `SupportsLaunchPreRegister` on the `harness.HarnessGrok` adapter retires redundant pre-exec registration once `SessionStart` HTTP pre-registration is active.

### Check

- Unit tests cover dual-case payload parsing, `summary.json` lookup (both direct percent-encoded paths and >255-byte hashed fallback directories), 6-tool `PreToolUse` parity/secret patching without cross-session secret leaks, `PostToolUse` `0o600` credential caching, and `SessionStart` loopback pre-registration degradation when the broker is offline.
- `internal/setup/setup_test.go` tests verify Grok `hooks.json` command rewriting, `plugin.json` manifest overrides, and non-destructive `~/.grok/config.toml` `[plugins].enabled` merging.

## Transition

1. Add a structured Go TOML library to `go.mod` for non-destructive `~/.grok/config.toml` `[plugins].enabled` merging, and set `PreToolUseHookSchema: PreToolUseHookSchemaClaudeCode` on `harness.HarnessGrok`.
2. Implement `internal/hooks/grok.go` over `internal/hooks/lifecycle.go` and wire `grok-session-start`, `grok-prompt-submit`, `grok-pre-register`, and `grok-post-register` in `internal/cli/hook_cmds.go`.
3. Add standalone `plugins/grok/hooks.json`, declare `"mcpServers": "./mcp.json"` and `"hooks": "./hooks.json"` in `plugins/grok/plugin.json`, register `HooksRel: []string{"hooks.json"}` on `harness.HarnessGrok` in `internal/core/harness/harness.go`, and wire `[plugins].enabled` merging into `internal/setup/setup.go`.
4. Add unit tests covering every hook lifecycle event, title lookup path, and setup output, then run `go test ./...` and `nix flake check`.
