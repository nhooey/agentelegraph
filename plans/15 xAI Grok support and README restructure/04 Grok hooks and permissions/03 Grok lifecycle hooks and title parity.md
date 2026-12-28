---
state: proposed
needs:
  - live-grok-binary-smoke-gate
  - extract-shared-lifecycle-hook-helpers
  - grok-cli-adapter-plugin-and-launch
touches:
  - Cargo.toml
  - src/core/harness/mod.rs
  - src/core/harness/grok.rs
  - src/hooks/mod.rs
  - src/hooks/grok/mod.rs
  - src/cli/args.rs
  - src/cli/harness/hook/mod.rs
  - src/cli/harness/hook/grok.rs
  - src/setup/mod.rs
  - plugins/grok/hooks.json
observed-commit: d50c901
---

# Grok lifecycle hooks and title parity

## Observed state

Phase 1 Grok support relies on pre-exec launch pre-registration and `DisplayCapability::SkillEcho` without native `SessionStart`, `UserPromptSubmit`, `PreToolUse`, or `PostToolUse` hooks or `$GROK_HOME/sessions/.../summary.json` title parity enforcement.

## Desired state

- `src/hooks/grok/` delegates core pre-registration, 6-tool patching, and secret caching to `src/hooks/lifecycle.rs` while owning Grok-specific concerns:
  - Dual camelCase/snake_case payload deserialization (`#[serde(alias = "...")]`) matching the verified smoke-gate stdin schema.
  - O(1) native session title lookup from `$GROK_HOME/sessions/<encoded-cwd>/<session-id>/summary.json` using pinned `percent-encoding` with a bounded fallback scan across `$GROK_HOME/sessions/*/<session-id>/summary.json` for >255-byte hashed `<cwd>` folders.
  - Automatic injection of `conversation_id` (`GROK_SESSION_ID` / payload session ID) and `metadata.transcript_path` (`updates.jsonl`) plus safe `tmux_pane` metadata on `register`.
  - Verified `PreToolUse` stdout envelope (`PreToolUseHookSchema::ClaudeCode` or `PreToolUseHookSchema::Grok`, per smoke gate) and verified `DisplayCapability` upgrade only if `PostToolUse` `systemMessage` renders cleanly in `grok`.
- Standalone `plugins/grok/hooks.json` (or `plugins/grok/hooks/hooks.json`, per `live-grok-binary-smoke-gate` verification of portable `agent-plugins.org` v1.1.0 root `hooks.json` vs. Claude-style `hooks/hooks.json`) wires `SessionStart`, `UserPromptSubmit`, `PreToolUse`, and `PostToolUse` to `agentelegraph hook grok-*` subcommands, embedded in `GrokAdapter` alongside root `plugin.json` and `mcp.json` and installed by `agentelegraph setup --clients grok` (plus format-preserving `toml_edit` `~/.grok/config.toml` registration only if required by `live-grok-binary-smoke-gate`).
- `GrokAdapter::supports_launch_pre_register` retires redundant pre-exec registration once `SessionStart` HTTP pre-registration is active.

### Check

- Unit tests cover dual-case payload parsing, `summary.json` lookup (both direct percent-encoded paths and >255-byte hashed fallback directories), 6-tool `PreToolUse` parity/secret patching without cross-session secret leaks, `PostToolUse` `0o600` credential caching, and `SessionStart` loopback pre-registration degradation when the broker is offline.
- `src/setup/mod.rs` tests verify Grok hooks config command rewriting (`hooks.json` or `hooks/hooks.json` per smoke gate, and `toml_edit` non-destructive config merging if enabled by the smoke gate).

## Transition

1. Apply the verified schema answers from `live-grok-binary-smoke-gate`: declare `percent-encoding` (and `toml_edit` only if needed) in `Cargo.toml`, and add `PreToolUseHookSchema::Grok` only if Grok rejects the Claude `hookSpecificOutput` envelope.
2. Implement `src/hooks/grok/` and `src/cli/harness/hook/grok.rs` over `src/hooks/lifecycle.rs`, wiring `HookCommand::{GrokSessionStart, GrokPromptSubmit, GrokPreRegister, GrokPostRegister}` in `src/cli/args.rs` and `src/cli/harness/hook/mod.rs`.
3. Add standalone `plugins/grok/hooks.json` (or `plugins/grok/hooks/hooks.json` per smoke gate), register `hooks_config` / `hooks_rel` on `GrokAdapter`, and update `setup` if the smoke gate requires `~/.grok/config.toml` plugin registration.
4. Add unit tests covering every hook lifecycle event, title lookup path, and setup output.
