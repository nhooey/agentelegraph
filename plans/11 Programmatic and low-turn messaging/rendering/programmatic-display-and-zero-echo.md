---
state: implemented
needs:
  - antigravity-hook-pre-registration
  - stdio-mcp-reconnect-proxy
touches:
  - src/core/display/mod.rs
  - src/core/harness.rs
  - src/protocol/mcp.rs
  - src/broker/register.rs
  - src/broker/send.rs
  - src/broker/service.rs
  - src/broker/wait.rs
  - src/hooks/antigravity/state_cache.rs
  - src/hooks/antigravity/prompt_submit.rs
  - src/hooks/antigravity/post_invocation.rs
  - src/hooks/claude/post_register.rs
  - src/hooks/claude/post_wait.rs
  - src/cli/hook/antigravity.rs
  - src/cli/hook/claude.rs
  - src/cli/hook/mod.rs
  - src/proxy/transport.rs
  - src/config/model.rs
  - config/defaults.yaml
  - config/schema.yaml
  - plugins/harnesses/antigravity/hooks.json
  - plugins/harnesses/claude/hooks/hooks.json
  - plugins/harnesses/opencode/agentelegraph.ts
  - skills/agentelegraph/SKILL.md
observed-commit: dfa6202
---

# Zero-echo programmatic rendering across harnesses

## Observed state

`src/core/harness.rs` maps `Harness::Antigravity` and `Harness::Codex` to `InboundDisplayCapability::SkillEcho`, while `Harness::ClaudeCode` and `Harness::OpenCode` suppress verbatim echoing only for inbound `wait_for_message` responses (`echo_rendered: false`).
`RegisterResponse`, `SendMessageResponse`, `RevokeMessageResponse`, and `ListSessionsResponse` (`src/protocol/mcp.rs`) unconditionally serialize `rendered` Markdown strings, and `skills/agentelegraph/SKILL.md` directs models to copy those strings verbatim into assistant replies, burning output tokens and adding generation latency on every broker operation.
In Antigravity, `PostToolUse` hooks do not receive the original tool result on stdin and support only `overwriteResult`, whereas `SessionStart`, `PreInvocation`, and `PostInvocation` hooks document `injectSteps` with `systemMessage: ""` and `metadata.user_markdown` for zero-token inline Markdown rendering to the user.

## Desired state

- **Unified per-harness display capability and `echo_rendered` contract:**
  - `src/core/display/mod.rs` and `src/core/harness.rs` generalize `InboundDisplayCapability` into a per-harness display capability enum (`ProgrammaticInlineMarkdown` for hook-enabled Antigravity, `ProgrammaticChannelAndHook` for Claude Code, `ProgrammaticTuiToast` for OpenCode, and `SkillEcho` for Codex and hookless clients), governed by `display.programmatic_render` (`auto` | `always` | `never`, defaulting to `auto` in `config/defaults.yaml` and `config/schema.yaml`).
  - `RegisterResponse`, `SendMessageResponse`, `RevokeMessageResponse`, `ListSessionsResponse`, and `WaitForMessageResponse` (aligning cleanly with Plan `04`'s `CommandEnvelope<T>` without duplicating Plan `04`'s quoted-metadata `toolSummary` templates) expose `echo_rendered: bool` and omit `rendered` (`Option<String>`, `skip_serializing_if = "Option::is_none"`) whenever `echo_rendered` is `false`.
- **Antigravity zero-echo inline rendering via `metadata.user_markdown`:**
  - Hooks (`SessionStart`, `PreInvocation`) and `agentelegraph mcp-proxy` append formatted Markdown cards (`register`, `send_message`, `revoke_message`, `list_sessions`, `wait_for_message`) into an owner-only (`0o600`) per-conversation pending-display queue under `$XDG_STATE_HOME/agentelegraph/antigravity/display/`.
  - A `PostInvocation` hook (`agentelegraph hook antigravity-post-invocation` wired in `plugins/harnesses/antigravity/hooks.json`) and `PreInvocation` (`invocationNum == 0` when woken by a completed background `wait_for_message`) atomically drain pending cards and emit `injectSteps` carrying `{"systemMessage": {"systemMessage": "", "metadata": {"user_markdown": "<cards>"}}}` so Antigravity renders every broker card inline to the user at zero model input and output tokens.
- **Claude Code and OpenCode parity:**
  - Claude Code `PostToolUse` hooks extend `src/hooks/claude/` and `plugins/harnesses/claude/hooks/hooks.json` so `register`, `send_message`, `revoke_message`, and `list_sessions` (plus `wait_for_message`) display concise `systemMessage` cards programmatically, matching `echo_rendered: false`.
  - OpenCode `tool.execute.after` in `plugins/harnesses/opencode/agentelegraph.ts` displays concise toasts for broker mutations alongside inbound messages, matching `echo_rendered: false`.
- **Single clear skill rule:**
  - `skills/agentelegraph/SKILL.md` replaces per-tool echo rules with one uniform invariant: print `rendered` verbatim if and only if `echo_rendered` is `true` and `rendered` is present; when `echo_rendered` is `false`, omit verbatim card echoes and rely on programmatic harness display alongside Plan `04`'s quoted-metadata `toolSummary` rows.

## Transition

- Add `display.programmatic_render` to `config/defaults.yaml`, `config/schema.yaml`, and `src/config/model.rs`, and extend `src/core/display/mod.rs` and `src/core/harness.rs` with `ProgrammaticInlineMarkdown` capability resolution.
- Make `rendered` optional with `echo_rendered: bool` across `RegisterResponse`, `SendMessageResponse`, `RevokeMessageResponse`, and `ListSessionsResponse` in `src/protocol/mcp.rs` and `src/broker/` (`register.rs`, `send.rs`, `service.rs`, `wait.rs`), keeping `echo_rendered: true` as the safe fallback when programmatic rendering is disabled or unsupported.
- Implement the atomic per-conversation pending-display queue in `src/hooks/antigravity/state_cache.rs`, write cards from hooks and `src/proxy/transport.rs`, and add `src/hooks/antigravity/post_invocation.rs` + `HookCommand::AntigravityPostInvocation` wired into `plugins/harnesses/antigravity/hooks.json`.
- Extend `src/hooks/claude/` and `plugins/harnesses/claude/hooks/hooks.json` plus `plugins/harnesses/opencode/agentelegraph.ts` to display non-wait confirmations programmatically, and simplify `skills/agentelegraph/SKILL.md`.
- Add unit and integration tests verifying `echo_rendered: false` payload omission, atomic display-queue draining without duplicate renders, `systemMessage: ""` + `metadata.user_markdown` JSON compliance, and fallback `SkillEcho` behavior for Codex.
