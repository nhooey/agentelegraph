---
state: implemented
needs: []
touches:
  - src/cli/session_title.rs
  - src/hooks/antigravity/client.rs
  - src/hooks/antigravity/session_start.rs
  - src/launch/mux_title.rs
observed-commit: 48307bb
---

# Session-title latency and resumed SessionStart sync confirmation

## Observed state

Two Antigravity title-synchronization rough edges slow down session startup and resume:

- `agentelegraph session-title --set` has been observed taking ~10–11 seconds in live sessions.
  In `src/hooks/antigravity/client.rs`, `conversation_service_client` sets `CONVERSATION_SERVICE_TIMEOUT = Duration::from_secs(5)` without an explicit `connect_timeout`, HTTP/1.1 preference, or IPv4 loopback fast-path (so `localhost:<port>` dual-stack connect attempts or slow `UpdateConversation` calls can stall up to `5 s` per request), and in `src/cli/session_title.rs`, `run` subsequently invokes `sync_mux_title_from_env` (`src/launch/mux_title.rs`), which runs `cmux rename-tab` / `tmux rename-window` synchronously via `std::process::Command::status()` with no timeout at all.
- On resumed `agy --continue` / `--resume` sessions (`AGENTELEGRAPH_LAUNCH_NAME` unset), `handle_session_start_at` (`src/hooks/antigravity/session_start.rs`) has two gaps:
  - When local cache state exists, `format_resumed_session_start_system_message` tells the agent `"Pass session_id: ... when calling register (or run agentelegraph session-title --ensure if you need to verify the live title)"` instead of confirming that the conversation title is already synced so the agent can skip `agentelegraph session-title`.
  - When no local cache file exists yet for a resumed conversation, `handle_session_start_at` immediately returns `{}` without querying `ConversationService` (`GetConversation`) to read the live title, seed the local state cache, sync `mux_title`, and emit the title-sync confirmation.

## Desired state

- `agentelegraph session-title --set` (and `--ensure` / bare get) completes in sub-second wall-clock time on local `ConversationService` and multiplexer setups, and fails fast with clear diagnostics when an upstream local endpoint hangs:
  - `conversation_service_client` (`src/hooks/antigravity/client.rs`) configures bounded connect and request timeouts, enforces direct loopback delivery (`no_proxy()`), and avoids avoidable dual-stack `localhost` connect stalls when targeting loopback addresses.
  - `sync_mux_title_with` / `SystemMuxTitleSink` (`src/launch/mux_title.rs`) bounds external `cmux`/`tmux` subprocess execution with a short timeout (or non-blocking / bounded wait) so a slow or hung multiplexer IPC socket can never stall `session-title` or `SessionStart` for multiple seconds.
  - Lightweight timing instrumentation (debug tracing or optional timing diagnostics) pinpoints `ConversationService` HTTP vs `mux_title` subprocess duration so regressions are immediately visible.
- `antigravity-session-start` (`src/hooks/antigravity/session_start.rs`) emits an explicit title-sync confirmation on `--resume` / `--continue` whenever the conversation title is known (from the local state cache or via a fast `GetConversation` lookup when `ConversationServiceEnv` is present and the cache is absent or missing `title`):
  - When `GetConversation` returns a live title on an uncached resume, `SessionStart` persists `title` into `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json`, syncs `mux_title`, and emits `injectSteps` confirming the synced title and instructing the model to skip running `agentelegraph session-title`.
  - When cached state already records `title` on resume, `format_resumed_session_start_system_message` explicitly confirms that the conversation title is already synced and instructs the model to skip `agentelegraph session-title` while preserving the non-leaking `session_secret` status note.

## Transition

- Profile `agentelegraph session-title --set` locally (separating `ConversationService` HTTP connect/response time from `sync_mux_title_from_env` / `cmux` subprocess time) to confirm which leg dominates the ~10–11 s delay.
- Tighten `conversation_service_client` and request handling in `src/hooks/antigravity/client.rs` (explicit `connect_timeout`, bounded request timeout, IPv4 loopback normalization for `localhost` where appropriate, and debug timing logs).
- Bound `SystemMuxTitleSink::run_command` in `src/launch/mux_title.rs` with a short subprocess timeout so best-effort mux title updates never block `session-title` or hooks for seconds.
- Update `handle_session_start_at` and `format_resumed_session_start_system_message` in `src/hooks/antigravity/session_start.rs` to:
  - Query `GetConversation` on `--resume` / `--continue` when cached `title` is absent and `ConversationServiceEnv` is available, persisting the discovered title into `state_cache.rs`.
  - Emit a clear "conversation title is already set ... skip running `agentelegraph session-title`" confirmation in the resumed `injectSteps` message (without ever exposing raw `session_secret` values).
- Add unit and mock-HTTP tests in `src/hooks/antigravity/client.rs`, `src/launch/mux_title.rs`, `src/cli/session_title.rs`, and `src/hooks/antigravity/session_start.rs` covering bounded timeouts, uncached-resume `GetConversation` discovery, and resumed title-sync confirmation, then run `cargo test`.
