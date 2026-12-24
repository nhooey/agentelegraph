---
state: implemented
needs:
  - unified-credential-store-and-patcher
touches:
  - src/hooks/claude/
  - src/hooks/antigravity/
  - src/hooks/metadata.rs
  - src/cli/harness/hook/
  - src/cli/harness/launch/mod.rs
  - src/cli/broker/credentials.rs
  - src/launch/mod.rs
  - plugins/claude/hooks/hooks.json
  - plugins/antigravity/hooks.json
  - tests/integration/launch_cli.rs
observed-commit: d0c971c
---

# Cross-harness pre-registration, 6-tool PreToolUse, and hook hardening

## Observed state

With default `launch.hook_pre_register: true`, `agentelegraph launch codex` writes secrets under `codex/` that neither `src/cli/broker/credentials.rs` nor hooks read (locking Codex out for `ttl_seconds`), Claude and Antigravity `PreToolUse` hooks match only `register|wait` so pre-registered `on-demand`/`send-only` sessions fail with `SessionNotBound` on `send`, `revoke`, `ack`, and `query`, `src/cli/broker/credentials.rs` copies ambient secrets onto `--from <other>` without verifying `cached.session_id == requested`, Claude `PostToolUse` ignores real broker `query`/`ack` cards without fabricated `"echo_rendered": false`, `AGENTELEGRAPH_DISABLE` is ignored by hooks and omitted by direct launch, and Antigravity and Claude hooks have precedence, fail-closed RPC, metadata, version-detection, and mode-parsing bugs.

## Desired state

- `src/cli/broker/credentials.rs`, `src/cli/harness/launch/mod.rs` (replacing `codex_state_file_path`), Claude hooks, and Antigravity hooks read and write exclusively through `src/hooks/state_store.rs` (including `codex/`), and ambient CLI credential resolution fills a cached secret only when `cached.session_id` matches the requested session ID.
- Claude (`plugins/claude/hooks/hooks.json`, `src/hooks/claude/pre_register.rs`) and Antigravity (`plugins/antigravity/hooks.json`, `src/hooks/antigravity/pre_register.rs`) `PreToolUse` hooks match all six MCP tools (`register`, `wait`, `send`, `revoke`, `ack`, `query`) and delegate to `src/hooks/patch.rs` with `--direct-http` parity so pre-registered `on-demand` and `send-only` sessions succeed on every tool without `SessionNotBound`.
- Claude `PostToolUse` (`src/hooks/claude/post_wait.rs`) renders programmatic cards for real broker `query` and `ack` JSON payloads whenever `programmatic_render != Never` without requiring `"echo_rendered": false` on DTOs that omit it.
- `build_direct_launch_spec` (`src/launch/mod.rs`) sets `AGENTELEGRAPH_DISABLE=1`, `exec_direct_launch` scrubs `ENV_LAUNCH_RESUME_TOKEN`, and all Claude and Antigravity hook entrypoints short-circuit cleanly when disabled.
- Antigravity hooks standardize `stdin > env` `conversation_id` precedence, degrade `PreToolUse` `ConversationService` HTTP errors to cached fallback, share one case-insensitive `AntigravityToolCall` extractor and one `resolve_broker_base_url_from_config` helper (with `load_shipped_defaults()` fallback), propagate `cmux_workspace`, `transcript_path`, and `mode` in `attempt_http_pre_register`, and fall back to `detect_agy_version()` in `PostInvocation`.
- Claude `UserPromptSubmit` (`src/hooks/claude/prompt_submit.rs`) uses `matched.mode` from `parse_register_prompt`, skips pre-registration when the transcript title mismatches, and prefers `cached_state.mode` over `env.launch_mode`.

### Check

- Hook and E2E integration tests prove pre-registered `on-demand` and `send-only` Codex, Claude, and Antigravity sessions execute `send`, `revoke`, `ack`, and `query(view: "messages")` cleanly, while `--from <other>` in `credentials.rs` never leaks an ambient secret.
- Unit tests in `src/hooks/claude/post_wait.rs` deserialize real `AckMessageResponse` and `QueryResponse` wire payloads (no fabricated `"echo_rendered"` fields) and verify rendered cards.
- Tests in `tests/integration/launch_cli.rs` and hook modules verify `AGENTELEGRAPH_DISABLE=1` / `--no-agentelegraph -- --continue` skips pre-registration, Antigravity `PreToolUse` degrades gracefully on RPC errors, and Claude `UserPromptSubmit` preserves `matched.mode` and `/rename` transcripts.

## Transition

1. Cut `src/cli/broker/credentials.rs` and `src/cli/harness/launch/mod.rs` over to `src/hooks/state_store.rs` (including `codex/` lookup and exact `session_id` ownership checks) and remove `codex_state_file_path`.
2. Wire `src/hooks/patch.rs` across `plugins/claude/hooks/hooks.json`, `plugins/antigravity/hooks.json`, `src/hooks/claude/pre_register.rs`, and `src/hooks/antigravity/pre_register.rs` for all six MCP tools with `--direct-http` parity.
3. Fix `AGENTELEGRAPH_DISABLE=1` and `ENV_LAUNCH_RESUME_TOKEN` scrubbing in `src/launch/mod.rs` and hook entrypoints, update Claude `post_wait.rs` and `prompt_submit.rs`, and apply the Antigravity precedence, fail-open, shared extractor, `resolve_broker_base_url_from_config`, metadata, and `detect_agy_version()` fixes.
4. Replace fabricated wire JSON fixtures in `post_wait.rs` and add cross-harness pre-registration, `AGENTELEGRAPH_DISABLE`, and credential-isolation tests.
