---
state: implemented
needs:
  - agy-push-and-hook-canaries
touches:
  - src/channels/mod.rs
  - src/broker/service.rs
  - src/broker/register.rs
  - src/broker/send.rs
  - src/server/mcp.rs
  - src/cli/mod.rs
  - src/cli/push_bridge.rs
  - plugins/harnesses/antigravity/sidecars/agentelegraph-push/sidecar.json
  - flake.nix
observed-commit: dfa6202
---

# Multi-driver PushChannelRegistry and opt-in Antigravity App sidecar bridge

## Observed state

`src/channels/mod.rs` hardcodes `ChannelRegistry` specifically for Claude Code's `notifications/claude/channel` notification method, and `BrokerMcpHandler::get_info` (`src/server/mcp.rs`) advertises only `experimental["claude/channel"]`.
`RegisterParams` (`src/protocol/mcp.rs`) exposes a Claude-specific boolean `supports_claude_channel`, and `SendMessageResponse` reports only `pushed_via_claude_channel`.
For Antigravity App (desktop), Antigravity documents plugin-bundled Sidecars (`<plugin>/sidecars/<name>/sidecar.json`, enabled explicitly in `~/.gemini/config/config.json`) with the `agentapi send-message <conversation_id> <prompt>` CLI injected on `PATH`, while Antigravity CLI (`agy`) does not support Sidecars and `ConversationService` documents no message-injection RPC.

## Desired state

- **Transport-agnostic `PushChannelRegistry`:**
  - `src/channels/mod.rs` generalizes `ChannelRegistry` into `PushChannelRegistry` keyed by `SessionId` with an explicit `PushDriver` enum (`ClaudeMcpChannel`, future `AntigravityMcpChannel`, and local event-bridge subscribers), keeping wire compatibility with `notifications/claude/channel` and `pushed_via_claude_channel` while eliminating Claude-only coupling in `BrokerService`.
  - When `send_single_message` or `send_filtered_message` enqueues a message, `PushChannelRegistry::push_message` dispatches to the session's active push driver without dropping SQLite durability; disconnected subscribers are unregistered cleanly on send failure.
- **Opt-in Antigravity App (desktop) sidecar bridge (`agentelegraph push-bridge`):**
  - `src/cli/mod.rs` and `src/cli/push_bridge.rs` provide `agentelegraph push-bridge --harness antigravity-app` that subscribes to inbound broker messages for registered `antigravity` sessions carrying a recorded `conversation_id` (populated via [Peer conversation ID and transcript metadata](../../10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md) or local state cache) and invokes Antigravity App's documented `agentapi send-message <conversation_id> "<formatted message>"` executable from `PATH` with bounded timeout and structured error logging.
  - `plugins/harnesses/antigravity/sidecars/agentelegraph-push/sidecar.json` packages the sidecar manifest for Antigravity App users (never enabled implicitly, never invoked in `agy` CLI, and strictly refusing to call undocumented `ConversationService` methods).
  - If `agentapi` is absent on `PATH` (for example under `agy` CLI or IDE extensions), `agentelegraph push-bridge` logs a clear diagnostic and exits cleanly without retry storms, leaving `agy` CLI on its parked `wait_for_message` + `mcp-proxy` path.

## Transition

- Refactor `ChannelRegistry` in `src/channels/mod.rs` into `PushChannelRegistry` with an explicit `PushDriver` enum and preserve existing `notifications/claude/channel` behavior and tests verbatim.
- Add `Command::PushBridge` in `src/cli/mod.rs` and implement `src/cli/push_bridge.rs` with injectable command-runner traits for hermetic unit tests (verifying `agentapi send-message <conversation_id> <payload>` invocation, missing-`agentapi` clean exit, and graceful backoff).
- Add the standalone `plugins/harnesses/antigravity/sidecars/agentelegraph-push/sidecar.json` manifest and wire optional Nix store-path substitution in `flake.nix`.
- Add unit and integration tests covering `PushChannelRegistry` dispatch across drivers and hermetic `push-bridge` delivery against a mock `agentapi` binary.
