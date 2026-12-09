---
state: proposed
needs:
  - 05 Plugin runtime and config/goal
touches:
  - docs/plugin-protocol.md
  - src/plugins/multiplexer.rs
  - src/plugins/mod.rs
observed-commit: b784864
---

# Multiplexer capability wire contract

## Observed state

Multiplexer interaction in `agentelegraph` is one-way and hardcoded: `src/launch/mux_title.rs` inspects `CMUX_SURFACE_ID` and `TMUX` directly to shell out to `cmux` or `tmux` for tab/window renaming, and `plugins/harnesses/opencode/agentelegraph.ts` duplicates those invocations.
No protocol exists for querying live multiplexer coordinates (`workspace`, `group`, `surface`, `title`, `metadata`) to enrich broker session metadata, nor for optional multiplexer notifications or status badges.

## Desired state

- A plugin advertising `capabilities.multiplexer` in its `initialize` response implements bidirectional `multiplexer/*` operations over the shared stdio JSON-RPC 2.0 wire contract:
  - `multiplexer/detect`: inspects inherited process environment and multiplexer state, returning `{ matched: bool, mux: string | null, workspace: string | null, group: string | null, surface: string | null, title: string | null, metadata: map<string, string> }`.
  - `multiplexer/set_title`: takes `{ title: string, scope?: "tab" | "workspace" | "both", surface?: string }` (with control characters stripped or rejected safely), updates the active tab/window title (plus workspace title only when configured or explicitly requested), and returns `{ updated: bool }`.
  - `multiplexer/notify` (optional, gated by `capabilities.multiplexer.notify: true`): takes `{ title: string, body: string, urgency?: "low" | "normal" | "high" }` and delivers a multiplexer-native notification.
  - `multiplexer/status_badge` (optional, gated by `capabilities.multiplexer.status_badge: true`): takes `{ text: string | null, state?: "idle" | "listening" | "unread" | "error" }` to update or clear a pane/tab status indicator.
- The host evaluates configured multiplexer plugins in `plugins.multiplexer.order` priority order using `OneShotPluginClient` (bounded by a tight `timeout_ms`, default `1000` ms) for CLI and hook paths, stopping at the first plugin whose `detect` returns `matched: true`, and optionally supports long-lived mode when a future multiplexer watcher requires persistent subscriptions.
- Multiplexer operations are strictly best-effort on caller paths: a missing binary, timeout, or plugin error logs a `tracing::debug!` or `tracing::warn!` diagnostic and never aborts `agentelegraph launch`, `agentelegraph session-title`, or agent hooks.
- `src/plugins/multiplexer.rs` defines strongly typed `serde` DTOs (`MuxDetectResult`, `MuxSetTitleParams`, `MuxNotifyParams`, `MuxStatusBadgeParams`, `MultiplexerCapabilities`) and a `MultiplexerDispatcher` that runs ordered plugin detection, dispatches `set_title`/`notify`/`status_badge`, and falls back to built-in OSC 2 (`\x1b]2;<title>\x07` written to `/dev/tty`) when no multiplexer plugin matches and `plugins.multiplexer.fallback == "osc2"`.

## Transition

- Extend `docs/plugin-protocol.md` with the complete `multiplexer/*` capability specification, capability flags (`detect`, `set_title`, `notify`, `status_badge`), one-shot fast-path guidance, and JSON request/response schemas.
- Create `src/plugins/multiplexer.rs` with typed DTOs, `MultiplexerDispatcher`, built-in OSC 2 `/dev/tty` fallback, and golden `serde_json` plus mock-plugin dispatch tests.
- Export `pub mod multiplexer;` from `src/plugins/mod.rs`.
