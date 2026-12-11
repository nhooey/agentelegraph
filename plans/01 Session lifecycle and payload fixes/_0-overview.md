---
state: proposed
needs:
  - single-shot-prompt-and-resume-cancel
  - clean-exit-deregister-and-reclaim
  - lean-mcp-response-payloads
  - session-title-latency-and-resume-sync
observed-commit: 48307bb
---

# Session lifecycle and payload fixes

## Observed state

Active multi-agent sessions reveal concrete reliability and usability defects across launch, exit/reclaim, MCP response sizing, and Antigravity title hooks:

- `agentelegraph launch agy` can inject two back-to-back copies of `/agentelegraph register ...` into `agy`'s Ink input box because `LaunchSpec::take_agy_interactive_prompt` in `src/launch/mod.rs` strips `--prompt-interactive` only when it sits at the exact trailing pair of `args`, and `src/launch/pty/io.rs` (`inject_prompt_into_pty`) relies on `PromptReadyWatcher` (`src/launch/exit_banner.rs`) and a fixed `50 ms` enter delay without a writer-side single-shot latch or full position-agnostic prompt stripping.
- On resumed `agy --continue` / `--resume` sessions, `resolve_cancel_session_id` in `src/launch/pty/io.rs` inspects only `state.session_id` from `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` and ignores `state.title`, while `run_pty_launch` drops exit-banner cancellation if `exit_rx` wins `tokio::select!` before `banner_rx` is polled and `evaluate_post_register_with_surface` in `src/hooks/antigravity/post_register.rs` misses alternate `PostToolUse` response shapes.
- Clean exit (`DELETE /mcp` in `src/server/http.rs` and `POST /waiters/cancel` in `src/broker/cancel.rs`) cancels parked waiters and deletes `mcp_sessions` rows, yet leaves the `sessions` row and its `session_secret` live in SQLite with a fresh `last_seen_at`, causing `decide_registration` (`src/core/model/session.rs`) to reject immediate relaunches under the same `session_id` with `UnauthorizedSession` until `sessions.ttl_seconds` expires.
- `WaitForMessageResponse` (`src/protocol/mcp.rs` and `src/broker/wait.rs`) duplicates every inbound message body three times (`messages[].body`, `rendered`, and `rendered_plain`), and `SendMessageResponse` (`src/broker/send.rs`) echoes the full outbound body alongside `rendered` (repeating it per recipient in `deliveries[]`), pushing modest messages and batches over Antigravity's tool-output truncation cap.
- `agentelegraph session-title --set` (`src/cli/session_title.rs`) can stall for ~10–11 seconds because `src/hooks/antigravity/client.rs` creates a fresh client with a `5 s` timeout and no connect timeout/IPv4 preference while `sync_mux_title_from_env` (`src/launch/mux_title.rs`) executes `cmux`/`tmux` synchronously without a timeout; meanwhile `handle_session_start_at` (`src/hooks/antigravity/session_start.rs`) skips `GetConversation` on uncached `--resume` sessions and omits a clear "skip `agentelegraph session-title`" confirmation when the resumed title is already synced.

## Non-goals

- Adopting external crates (`tempfile`, `which`, `chrono`, `shlex`, `wildmatch`, `anstyle-parse`, `etcetera`, `humantime`, `textwrap`, `comfy-table`) and deduplicating helper modules belong to [02 DRY and crate adoption](../02%20DRY%20and%20crate%20adoption/_0-overview.md).
- Replacing the five MCP tools with the uniform `query` / `CommandEnvelope<T>` surface belongs to [04 Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md); this plan fixes payload bloat on the current `send_message` and `wait_for_message` responses and defines the lean-payload invariant that `CommandEnvelope<T>` preserves.
- Extracting `cmux` and `tmux` into external multiplexer plugins belongs to [07 Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md); this plan bounds synchronous `mux_title` execution latency without redesigning the plugin seam.

## Rabbit holes

> [!WARNING]
> Do not relax `session_secret` enforcement for sessions with an active `wait_for_message` listener or live Claude channel subscriber, and never cancel sibling workspace listeners when a resumed session's `conversation_id` cannot be resolved.

- Do not rely on long wall-clock sleeps to work around Ink TUI prompt timing; keep PTY prompt injection strictly single-shot and deterministic across chunk boundaries.
- Do not break OpenCode TUI toasts or Claude `PostToolUse` inbox surfacing when trimming redundant fields from `wait_for_message` and `send_message`; verify both harness plugins against the lean response shape.
- Do not add network calls or unbounded subprocess waits inside `SessionStart` or `session-title`; every local RPC and mux command must stay bounded and fail open when optional integrations are unavailable.

## Architecture and domain split

- **Launch:** single-shot PTY prompt injection across `src/launch/mod.rs`, `src/launch/pty/state_machine.rs`, and `src/launch/pty/io.rs`, plus resilient resumed `/exit` cancellation (`state.session_id` -> `state.title` -> `ctx.session_name` fallback, post-exit `banner_rx` drain, and broader `antigravity-post-register` credential caching).
- **Broker:** clean-exit deregistration and reclaim semantics across `src/server/http.rs`, `src/broker/cancel.rs`, `src/broker/register.rs`, `src/core/model/session.rs`, and `src/storage/sqlite/sessions.rs` so cleanly exited sessions can be reclaimed immediately without enabling live-duplicate hijacking.
- **Protocol:** lean `send_message` and `wait_for_message` wire payloads in `src/protocol/mcp.rs`, `src/broker/send.rs`, `src/broker/wait.rs`, and `src/server/mcp.rs` that eliminate 2×–3× body duplication while keeping structured metadata, single `rendered` output, and Claude/OpenCode harness compatibility intact ahead of [04 Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md).
- **Hooks:** fast, bounded `agentelegraph session-title` execution in `src/cli/session_title.rs`, `src/hooks/antigravity/client.rs`, and `src/launch/mux_title.rs`, plus `SessionStart` title-sync confirmation on `--resume` / `--continue` in `src/hooks/antigravity/session_start.rs`.

```mermaid
flowchart LR
  launch["Launch (single-shot prompt and resume cancel)"]
  broker["Broker (clean-exit deregister and reclaim)"]
  protocol["Protocol (lean MCP response payloads)"]
  hooks["Hooks (session-title latency and resume sync)"]

  launch --> broker
```

## Desired state

- `agentelegraph launch agy` injects the initial `/agentelegraph register ...` prompt at most once per launch regardless of argument ordering, wrapper re-entry, or TUI/MCP readiness interleaving, and cleanly cancels only the exiting session's parked waiter on `/exit` across both fresh and `--continue` / `--resume` runs.
- Clean session exit (`DELETE /mcp` or scoped exit cancellation) marks or expires the exited session so an immediate relaunch under the same `session_id` succeeds without a `session_secret` collision while live sessions with active listeners remain protected against unauthorized takeover.
- `send_message` and `wait_for_message` responses serialize each message body once in the default payload (omitting redundant `rendered_plain` by default and omitting full outbound `body` echo on `send_message`), keeping Antigravity tool outputs well under truncation limits and compatible with Claude Code, OpenCode, and downstream `CommandEnvelope<T>` adoption in [04 Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md).
- `agentelegraph session-title --set` completes in sub-second wall-clock time on local `ConversationService` and mux setups, and `antigravity-session-start` emits a clear title-sync confirmation on `--resume` / `--continue` whenever the conversation title is already synced so agents skip redundant `session-title` calls.

### Check

- `cargo test` passes unit, PTY state-machine, hook, broker reclaim, storage parity, and lean-payload serialization tests with zero regressions.
- `cargo clippy --all-targets --all-features -- -D warnings` passes cleanly.
- `nix flake check` passes all Rust, formatting, and Nix evaluation checks.
