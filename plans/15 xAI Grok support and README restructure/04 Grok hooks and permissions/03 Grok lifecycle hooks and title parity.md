---
state: proposed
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
  - plugins/grok/hooks.json
observed-commit: cd83898
---

# Grok lifecycle hooks and title parity

## Observed state

Phase 1 Grok support relies on pre-exec launch pre-registration and `display.DisplayCapabilitySkillEcho` without native `SessionStart`, `UserPromptSubmit`, `PreToolUse`, or `PostToolUse` hooks or `$GROK_HOME/sessions/.../summary.json` title parity enforcement.

## Desired state

- `internal/hooks/grok.go` delegates core pre-registration, 6-tool patching, and secret caching to `internal/hooks/lifecycle.go` while owning Grok-specific concerns:
  - Dual camelCase/snake_case payload unmarshaling matching the verified smoke-gate stdin schema.
  - O(1) native session title lookup from `$GROK_HOME/sessions/<encoded-cwd>/<session-id>/summary.json` using Go stdlib `net/url` (`url.PathEscape`) with a bounded fallback scan across `$GROK_HOME/sessions/*/<session-id>/summary.json` for >255-byte hashed `<cwd>` folders.
  - Automatic injection of `conversation_id` (`GROK_SESSION_ID` / payload session ID) and `metadata.transcript_path` (`updates.jsonl`) plus safe `tmux_pane` metadata on `register`.
  - Verified `PreToolUse` stdout envelope (`harness.PreToolUseHookSchemaClaudeCode` or `harness.PreToolUseHookSchemaGrok`, per smoke gate) and verified `DisplayCapability` upgrade only if `PostToolUse` `systemMessage` renders cleanly in `grok`.
- Standalone `plugins/grok/hooks.json` (or `plugins/grok/hooks/hooks.json`, per `live-grok-binary-smoke-gate` verification of portable `agent-plugins.org` v1.1.0 root `hooks.json` vs. Claude-style `hooks/hooks.json`) wires `SessionStart`, `UserPromptSubmit`, `PreToolUse`, and `PostToolUse` to `agentelegraph hook grok-*` subcommands, embedded in the `harness.HarnessGrok` adapter alongside root `plugin.json` and `mcp.json` and installed by `agentelegraph setup --clients grok` (plus format-preserving `~/.grok/config.toml` registration via a Go TOML library only if required by `live-grok-binary-smoke-gate`).
- `SupportsLaunchPreRegister` on the `harness.HarnessGrok` adapter retires redundant pre-exec registration once `SessionStart` HTTP pre-registration is active.

### Check

- Unit tests cover dual-case payload parsing, `summary.json` lookup (both direct percent-encoded paths and >255-byte hashed fallback directories), 6-tool `PreToolUse` parity/secret patching without cross-session secret leaks, `PostToolUse` `0o600` credential caching, and `SessionStart` loopback pre-registration degradation when the broker is offline.
- `internal/setup/setup_test.go` tests verify Grok hooks config command rewriting (`hooks.json` or `hooks/hooks.json` per smoke gate, and non-destructive `~/.grok/config.toml` merging if enabled by the smoke gate).

## Transition

1. Apply the verified schema answers from `live-grok-binary-smoke-gate`: add a format-preserving Go TOML library to `go.mod` only if needed, and add `harness.PreToolUseHookSchemaGrok` only if Grok rejects the Claude `hookSpecificOutput` envelope.
2. Implement `internal/hooks/grok.go` over `internal/hooks/lifecycle.go` and wire `grok-session-start`, `grok-prompt-submit`, `grok-pre-register`, and `grok-post-register` in `internal/cli/hook_cmds.go`.
3. Add standalone `plugins/grok/hooks.json` (or `plugins/grok/hooks/hooks.json` per smoke gate), register `HooksRel` on the `harness.HarnessGrok` adapter in `internal/core/harness/harness.go`, and update `internal/setup/setup.go` if the smoke gate requires `~/.grok/config.toml` plugin registration.
4. Add unit tests covering every hook lifecycle event, title lookup path, and setup output, then run `go test ./...` and `nix flake check`.
