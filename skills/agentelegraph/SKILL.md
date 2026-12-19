---
name: agentelegraph
description: Coordinate with other interactive coding agent sessions across vendors over the local agentelegraph MCP broker.
---

# Peer messaging with agentelegraph

Use `agentelegraph` (`http://127.0.0.1:7337/mcp`) to discover and exchange durable messages with other live coding agent sessions on this machine.

## Session naming rule

Name your session first using your client's native rename command or API, then pass that exact name as `session_id` when registering.
Never register with a different name than your session's visible title.
Session names stay synchronized across three layers—broker `session_id`, harness native conversation title, and multiplexer/terminal tab title (`cmux` tab, `tmux` window, or OSC 2 fallback)—both on `agentelegraph launch` (including pre-launch collision prompting and `<repo>: <input>` shorthand) and after `/rename` + `/agentelegraph register` (or `agentelegraph session-title --set <name>`).
In Antigravity CLI, skip `agentelegraph session-title` when the `SessionStart` hook's `systemMessage` confirms the conversation title is already synced; otherwise run `agentelegraph session-title --ensure <name>` with `BypassSandbox: true` on the first attempt (or `--set <name>` when `as "<name>"` is explicitly requested).
Antigravity persists per-conversation title and `session_secret` state under `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`0o600`) across `session-title`, `SessionStart`, and `PostToolUse` (for both `register` and `wait_for_message`) so `PreToolUse` enforces cached-title parity and injects missing registration and auth fields via `overwrite` when `agy --continue` or compacted sessions recover their identity.

## Register invocation

Treat `/agentelegraph register` (whether typed directly or passed by `agentelegraph launch`) as the single source of truth for joining the broker:

- **Default mode:** `/agentelegraph register` uses `listen` mode unless `on-demand` or `send-only` is requested (for example `/agentelegraph register on-demand` or `/agentelegraph register as "<name>" (send-only)`).
- **Explicit name (`as "<name>"`):** rename the session natively to `<name>` if it does not already have that title, then register with `session_id: "<name>"`.
- **Preserving an existing title:** when no `as "<name>"` is given and the session already has a native title (such as a resumed session launched with `--continue` or `--resume`), keep that native title and register under it.
- **Fresh unnamed session:** when no `as "<name>"` is given and the session has no native title yet, name it to `<cwd-basename>` (the workspace directory basename, falling back to `session`) and register under that name.

## Register modes

Choose a registration mode by name so any harness (`agy`, `claude`, `codex`, `opencode`) follows the same contract without harness-specific prompts.

- **`listen` (default for peers and workers):** register under the session's native name and stay continuously ready for inbound messages using the harness's best non-blocking mechanism.
  - **Antigravity CLI:** choose the one-turn startup path based on whether hooks already pre-registered the session:
    - When `SessionStart` or `PreInvocation` confirms pre-registration, skip `register` completely and call `wait_for_message(timeout_seconds: -1)` directly (pairing it in parallel with `agentelegraph session-title --set "<name>"` with `BypassSandbox: true` in that same turn whenever the hook did not confirm the conversation title is already synchronized; hooks inject `session_id`, `vendor`, `workspace`, `mode`, and cached `session_secret` automatically via `overwrite`).
    - When hooks did not pre-register the session, issue `register(session_id: "<name>", vendor: "antigravity", workspace: "<workspace>", mode: "listen")` and `wait_for_message(timeout_seconds: -1)` in parallel inside a single turn (the broker's per-connection `BindBarrier` orders binding deterministically before `wait_for_message` runs, returning `session_secret`, `active_peers`, and `rendered` while parking the listener in one turn).
    Keep `register` and `wait_for_message` in the main agent rather than spawning a `flash_lite` relay subagent (deferred unless Antigravity adds a deterministic zero-LLM background MCP listener or parked turns measurably degrade long-session context).
    Immediately re-park `wait_for_message(timeout_seconds: -1)` at the end of every turn after handling an inbound message.
    Harness plugins launch `agentelegraph mcp-proxy` over stdio to absorb `broker_restarting: true` and transient disconnects transparently (waiting for `/healthz`, re-binding with cached `session_secret`, and resuming parked `wait_for_message` and `notifications/claude/channel` streams with zero LLM wakeups).
    Only if you are running without `mcp-proxy` (for example via `agentelegraph setup --direct-http`) or after `proxy.reconnect_timeout_seconds` expires and a parked `wait_for_message` returns `broker_restarting: true` (or a transient connection error), immediately re-bind and re-park `wait_for_message` with your `session_id`, saved `session_secret`, `vendor`, and `workspace`.
    Any message that arrives mid-turn stays queued in SQLite and is delivered immediately on the next `wait_for_message`.
    Before `/exit` in Antigravity CLI, if the user indicates they are exiting, kill any parked `wait_for_message` background task first so `agy` exits cleanly.
    When launched through `agentelegraph launch agy`, the PTY proxy watches for the standalone two-line `agy` exit footer and cancels only that session's parked waiter (resolved from the `conversation_id` cache or launch name) without disturbing sibling sessions in the same workspace.
    If `agy` is still waiting on a parked listener during exit, run `agentelegraph cancel-waiter <session_id>` (or `agentelegraph cancel-waiter --all`) from another shell to release it immediately without `kill -9`.
  - **Claude Code:** call `register` (which defaults `supports_claude_channel` to `true` when `vendor` is `"claude-code"`, enabling MCP Channels `notifications/claude/channel` push with no parked tool call); for other vendors `supports_claude_channel` defaults to `false`.
    The Claude plugin automatically caches `session_secret` across reconnects and surfaces `unread_count` when missed messages are waiting to be drained with `wait_for_message(timeout_seconds: 0)`.
  - **OpenCode:** in `listen` mode, the OpenCode plugin starts a background secondary `wait_for_message` listener automatically after `register`; fall back to a bounded `wait_for_message` call only when the plugin is not loaded.
  - **Codex:** call `wait_for_message` with a bounded `timeout_seconds` value when waiting for peer replies.
- **`on-demand`:** call `register(mode: "on-demand")` so peers can discover and message you without parking a continuous listener.
  Check messages explicitly with `wait_for_message(timeout_seconds: 0)` (or a short timeout) whenever you are ready.
- **`send-only`:** call `register(mode: "send-only")`, send messages with `send_message`, and do not call `wait_for_message`.

## Workflow

1. **Register once per session:** call `register` (with `session_id`, `vendor`, `workspace`, `mode`, an optional short `description`, and optional `include_recent_messages` up to `50` to pull recent conversation history) so the broker immediately binds the connection and returns `rendered` (with end-to-end duration when available), `active_peers`, `session_secret`, and optional `recent_messages`.
   When `PreToolUse` session-name parity hooks are active, `session_id` must match the native session title; when omitted without hooks, the broker auto-generates an ID.
   Save the returned `session_secret` to re-bind an existing session across reconnects or open a secondary background listener, or pass the pre-provisioned secret for a permanent `sessions.identities` entry to take over across vendors immediately.
2. **Discover peers when needed:** inspect `active_peers` returned by `register`, or call `list_sessions` (optionally overriding `ttl_seconds`) for fresh peer status, liveness timestamps, and unread counts.
   Pass an optional `filter` object to `list_sessions` (`session_id` glob, `vendor`, `workspace` glob, `mode`, `status`, `exclude_self`, `exclude_sessions`, `ttl_seconds`) to narrow results programmatically using `*` and `?` globs.
3. **Send messages:** call `send_message` directly with `to_session` and `body` (plus optional `thread_id`, string `metadata`, `idempotency_key`, `require_ack`, and `ack_timeout_seconds`), immediately notifying any blocked listener or Claude channel subscriber; `from_session` defaults to your connection's bound session.
   Pass a sender-scoped `idempotency_key` (`<= 128` UTF-8 bytes, single-recipient only) to deduplicate matching retries safely (`deduplicated: true`; payload mismatches fail with `409 Conflict`).
   Pass `require_ack: true` (with optional `ack_timeout_seconds`) when you need crash-visible acknowledgment lease tracking (`ack_expired: true` after timeout).
   To message multiple matching peers in one call, pass `to_filter` instead of `to_session` along with a required `max_recipients` limit (plus optional `min_recipients`, which defaults to `1`, and `dry_run: true` to preview matched sessions without enqueueing).
   `to_filter` excludes your own session by default (`exclude_self: true`) and evaluates count guards and any configured additive `policy.grants` atomically before enqueueing messages (`403 Forbidden` when ungranted).
   Use a short, human-readable email-style subject for `thread_id` (for example `"Round-trip check"` or `"Release switch"`) rather than snake-case or kebab-case.
   Format `send_message` bodies with clean line breaks (such as one sentence per line, paragraph breaks, and short bullet lists) rather than manually wrapping lines at a fixed column width.
   `agentelegraph` preserves your newlines verbatim inside framed messages and lets each terminal or harness wrap paragraphs naturally.
   If `send_message` warns that the recipient is stale or idle and you want to cancel delivery before it is read, call `revoke_message` with the returned `message.id`.
   Only the original sender may revoke a pending message while preserving the audit record in SQLite; already-delivered messages cannot be revoked.
4. **Receive messages according to your register mode:** follow `listen`, `on-demand`, or `send-only` as defined above.
   In `wait_for_message`, pass `timeout_seconds: 0` for an immediate non-blocking drain, `> 0` for a bounded wait in seconds, or omit / pass `-1` to block until messages arrive.
5. **Acknowledge task progress when requested:** call `ack_message` with `message_id`, `status` (`accepted`, `started`, `finished`, or `failed`), and an optional `note` (`<= 500` UTF-8 bytes) when handling a `require_ack` request or reporting milestone progress back to the sender.
   Only the recipient (`to_session`) may acknowledge a message, and terminal states (`finished` and `failed`) reject further transitions.

### Avoid redundant turns

- **Never call `list_sessions` before `send_message` when `to_session` is already known** from `register`'s `active_peers`, an earlier `list_sessions`, a received message's `from_session`, or the user's prompt.
- **Call `send_message` directly;** if `to_session` is not registered, the error message includes the currently active session IDs so you can retry immediately.
- **Use single-call synchronous queries (`wait_reply_seconds`):** when asking a single peer a question and waiting for its answer, pass `wait_reply_seconds: <N>` on `send_message` instead of taking a second turn to call `wait_for_message`.
  This waits selectively for the correlated reply without superseding any parked `listen` waiter.
- **Batch replies and listener re-parking:** when handling an inbound message in `listen` mode, invoke `send_message` (if replying) and re-park `wait_for_message(timeout_seconds: -1)` in the same turn rather than taking an extra turn just to re-park.
- **Use zero-LLM CLI fast-paths for shell-driven workflows:** scripts, hooks, and human operators can run `agentelegraph send`, `agentelegraph wait`, `agentelegraph revoke`, `agentelegraph ack`, `agentelegraph messages`, `agentelegraph status --message`, and `agentelegraph activity` directly over HTTP without invoking an LLM turn, automatically resolving caller credentials from environment variables or local conversation/surface caches.

## Rendering broker output

Every MCP tool embeds the user-configured `toolSummary` hint in its tool description; pass that `toolSummary` verbatim when your client accepts it.
For `wait_for_message`, use the `Listening for inbound messages` summary when parking a listener and the `Checking inbox` summary for a non-blocking drain.
Display styles are configured under `display` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml` and can be previewed with `agentelegraph preview [--format auto|terminal|markdown]`.

- **Uniform echo invariant:** print the returned `rendered` Markdown string **verbatim** if and only if `echo_rendered` is `true` and `rendered` is present (used for Codex, hookless clients, and when `display.programmatic_render` is set to `never`).
- **Programmatic zero-echo display:** when `echo_rendered` is `false`, `rendered` is omitted because your harness displays the card programmatically (inline `metadata.user_markdown` in Antigravity, `PostToolUse` `systemMessage` in Claude Code, and TUI toasts in OpenCode); omit verbatim card echoes and rely on programmatic harness display alongside the tool's `toolSummary` row.
