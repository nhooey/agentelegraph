---
state: implemented
needs:
  - http-registration-and-client
touches:
  - src/hooks/antigravity/session_start.rs
  - src/hooks/antigravity/prompt_submit.rs
  - src/hooks/antigravity/state_cache.rs
  - src/cli/hook/antigravity.rs
  - src/cli/hook/mod.rs
  - src/launch/mod.rs
  - src/config/model.rs
  - config/defaults.yaml
  - config/schema.yaml
observed-commit: dfa6202
---

# Antigravity SessionStart and PreInvocation programmatic registration

## Observed state

`src/hooks/antigravity/session_start.rs` syncs the Antigravity conversation title via `ConversationService`, updates the local state cache, and emits an `injectSteps` `systemMessage` instructing the model to skip `agentelegraph session-title` and call `register`, still requiring at least one LLM turn to register even in `on-demand` and `send-only` modes.
`src/hooks/antigravity/prompt_submit.rs` runs synchronously via `SyncHookAction::AntigravityPromptSubmit` in `src/cli/hook/mod.rs`, recording only a timing file in `$XDG_CACHE_HOME/agentelegraph/register-timing/` and returning `{}` without synchronizing `ConversationService`, updating the multiplexer tab title, updating `state_cache.rs`, or calling the broker.
Because `PreInvocation` does not handle `/agentelegraph register as "<name>"`, manual mid-session registration still triggers LLM `agentelegraph session-title` shell calls and sandbox retry turns, and `src/launch/mod.rs` unconditionally appends `--prompt-interactive "/agentelegraph register ..."` for every `RegisterMode`.

## Desired state

- **`SessionStart` pre-registration:**
  - `src/hooks/antigravity/session_start.rs` resolves the session identity (`AGENTELEGRAPH_LAUNCH_NAME`, cached title/session ID, or live `GetConversation` title), workspace (`payload.cwd` / `workspacePaths`), registration mode (`AGENTELEGRAPH_LAUNCH_MODE`), `conversationId`, and cached `session_secret`, and calls `BrokerClient::register_session` over loopback HTTP (`POST /sessions/register`) whenever identity and workspace are known.
  - Successful pre-registration persists `session_id` and `session_secret` atomically into `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`0o600`), updates the surface mapping, synchronizes the multiplexer tab title, and emits `injectSteps` containing:
    - A concise model-facing `systemMessage` confirming the already-registered `session_id`, `mode`, `unread_count`, and compact `active_peers` list (never leaking `session_secret`), instructing `on-demand` and `send-only` sessions to skip `register` completely and `listen` sessions to proceed directly to a single `wait_for_message(timeout_seconds: -1)` call.
    - Inline user display metadata (`metadata.user_markdown`) carrying the formatted registration status card when programmatic display is active.
  - Broker unreachability or HTTP errors degrade cleanly to title-sync-only `injectSteps` or `{}` without slowing or failing startup.
- **Async `PreInvocation` `/agentelegraph register` handler:**
  - `AntigravityPromptSubmit` executes asynchronously in `src/cli/hook/mod.rs` and `src/cli/hook/antigravity.rs`, gating work on `invocationNum == 0` (and per-turn deduplication keyed by `conversationId` + prompt hash) so follow-up model steps within a turn incur near-zero overhead.
  - When `lastUserInput` matches `/agentelegraph register [as "<name>"] [listen|on-demand|send-only]` (parsed via an extended `parse_register_prompt` extracting both optional `session_id` and optional `mode`), `src/hooks/antigravity/prompt_submit.rs`:
    - Synchronizes `ConversationService` (`UpdateConversation` for explicit `as "<name>"`, or `GetConversation` + `UpdateConversation` fallback to `<cwd-basename>` when unset) when `ConversationServiceEnv` is available.
    - Updates `state_cache.rs` and synchronizes the multiplexer tab title immediately before Turn 1.
    - Calls `BrokerClient::register_session` over loopback HTTP using any cached `session_secret`, caches the confirmed credentials, and injects confirmed identity, `unread_count`, and `active_peers` via `injectSteps`.
    - Emits `"terminationBehavior": "terminate"` for completed `on-demand` and `send-only` prompts only when enabled and safe on the installed `agy` version (guarding against the pre-`1.5.29` protobuf scrubbing panic when pairing `terminate` with `metadata.user_markdown`).
- **Zero-turn `agentelegraph launch` for non-listening modes:**
  - `src/launch/mod.rs` omits `--prompt-interactive "/agentelegraph register ..."` for Antigravity `on-demand` and `send-only` launches when hook pre-registration is active (`launch.hook_pre_register: true` in `config/defaults.yaml` and `config/schema.yaml`), achieving zero LLM turns on startup while preserving `--prompt-interactive` for `listen` mode so Turn 1 parks `wait_for_message` immediately.

## Transition

- Extend `parse_register_prompt` in `src/hooks/timing.rs` to extract optional explicit `mode` alongside optional `session_id`.
- Add `BrokerClient::register_session` integration, credential caching, and compact `active_peers` / `unread_count` `injectSteps` formatting to `src/hooks/antigravity/session_start.rs`.
- Move `HookCommand::AntigravityPromptSubmit` from `SyncHookAction` to an async handler in `src/cli/hook/mod.rs` and `src/cli/hook/antigravity.rs`, and implement title sync, mux sync, state caching, HTTP pre-registration, and guarded zero-turn termination in `src/hooks/antigravity/prompt_submit.rs`.
- Add `launch.hook_pre_register` and `hooks.antigravity_pre_invocation_terminate` defaults to `config/defaults.yaml`, `config/schema.yaml`, and `src/config/model.rs`, and update `src/launch/mod.rs` to skip startup prompt injection for pre-registered `on-demand` and `send-only` launches.
- Add hermetic async tests covering `SessionStart` pre-registration (fresh launch, resumed reconnect, broker down), `PreInvocation` explicit rename + pre-registration (`invocationNum == 0` vs `> 0`), secret non-leakage, and zero-turn launch spec generation.
