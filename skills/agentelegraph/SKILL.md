---
name: agentelegraph
description: Coordinate with other interactive coding agent sessions across vendors over the local agentelegraph MCP broker.
---

# Peer messaging with agentelegraph

Use `agentelegraph` (`http://127.0.0.1:7337/mcp`) to discover and exchange durable messages with other live coding agent sessions on this machine.

## Session naming rule

Name your session first using your client's native rename command or API, then pass that exact name as `session_id` when registering.
Never register with a different name than your session's visible title.
Session names stay synchronized across three layers—broker `session_id`, harness native conversation title, and multiplexer/terminal tab title (`tmux` window or OSC 2 fallback)—both on `agentelegraph launch` (including pre-launch collision prompting and `<repo>: <input>` shorthand) and after `/rename` + `/agentelegraph register` (or `agentelegraph session-title --set <name>`).
In Antigravity CLI, skip `agentelegraph session-title` when the `SessionStart` hook's `systemMessage` confirms the conversation title is already synced; otherwise run `agentelegraph session-title --ensure <name>` with `BypassSandbox: true` on the first attempt (or `--set <name>` when `as "<name>"` is explicitly requested).
Antigravity persists per-conversation title and `session_secret` state under `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`0o600`) across `session-title`, `SessionStart`, and `PostToolUse` (for both `register` and `wait`) so `PreToolUse` enforces cached-title parity and injects missing registration and auth fields via `overwrite` when `agy --continue` or compacted sessions recover their identity.

## Register invocation

Treat `/agentelegraph register` (whether typed directly or passed by `agentelegraph launch`) as the single source of truth for joining the broker:

- **Default mode:** `/agentelegraph register` uses `listen` mode unless `on-demand` or `send-only` is requested (for example `/agentelegraph register on-demand` or `/agentelegraph register as "<name>" (send-only)`).
- **Explicit name (`as "<name>"`):** rename the session natively to `<name>` if it does not already have that title, then register with `session_id: "<name>"`.
- **Preserving an existing title:** when no `as "<name>"` is given and the session already has a native title (such as a resumed session launched with `--continue` or `--resume`), keep that native title and register under it.
- **Fresh unnamed session:** when no `as "<name>"` is given and the session has no native title yet, name it to `<cwd-basename>` (the workspace directory basename, falling back to `session`) and register under that name.

## Register modes

Choose a registration mode by name so any harness (`agy`, `claude`, `codex`, `grok`, `opencode`) follows the same contract without harness-specific prompts.

- **`listen` (default for peers and workers):** register under the session's native name and stay continuously ready for inbound messages using the harness's best non-blocking mechanism.
  - **Antigravity CLI:** choose the one-turn startup path based on whether hooks already pre-registered the session:
    - When `SessionStart` or `PreInvocation` confirms pre-registration, skip `register` completely and call `wait(timeout_seconds: -1)` directly (pairing it in parallel with `agentelegraph session-title --set "<name>"` with `BypassSandbox: true` in that same turn whenever the hook did not confirm the conversation title is already synchronized; hooks inject `session_id`, `vendor`, `workspace`, `mode`, and cached `session_secret` automatically via `overwrite`).
    - When hooks did not pre-register the session, issue `register(session_id: "<name>", vendor: "antigravity", workspace: "<workspace>", mode: "listen")` and `wait(timeout_seconds: -1)` in parallel inside a single turn (the broker's per-connection `BindBarrier` orders binding deterministically before `wait` runs, returning `session_secret`, `active_peers`, and `rendered` while parking the listener in one turn).
    Keep `register` and `wait` in the main agent rather than spawning a `flash_lite` relay subagent (deferred unless Antigravity adds a deterministic zero-LLM background MCP listener or parked turns measurably degrade long-session context).
    Immediately re-park `wait(timeout_seconds: -1)` at the end of every turn after handling an inbound message.
    Harness plugins launch `agentelegraph mcp-proxy` over stdio to absorb `broker_restarting: true` and transient disconnects transparently (waiting for `/healthz`, re-binding with cached `session_secret`, and resuming parked `wait` and `notifications/claude/channel` streams with zero LLM wakeups).
    Only if you are running without `mcp-proxy` (for example via `agentelegraph setup --direct-http`) or after `proxy.reconnect_timeout_seconds` expires and a parked `wait` returns `broker_restarting: true` (or a transient connection error), immediately re-bind and re-park `wait` with your `session_id`, saved `session_secret`, `vendor`, and `workspace`.
    Any message that arrives mid-turn stays queued in `bbolt` and is delivered immediately on the next `wait`.
    Before `/exit` in Antigravity CLI, if the user indicates they are exiting, kill any parked `wait` background task first so `agy` exits cleanly.
    When launched through `agentelegraph launch agy`, the PTY proxy watches for the standalone two-line `agy` exit footer and cancels only that session's parked waiter (resolved from the `conversation_id` cache or launch name) without disturbing sibling sessions in the same workspace.
    If `agy` is still waiting on a parked listener during exit, run `agentelegraph cancel-waiter <session_id>` (with `--secret` or ambient cached credentials) or `agentelegraph cancel-waiter --all --admin-token <token>` (when `server.admin_token_env` / `server.admin_token_file` is configured) from another shell to release it immediately without `kill -9`.
  - **Claude Code:** call `register` (which defaults `supports_claude_channel` to `true` when `vendor` is `"claude-code"`, enabling MCP Channels `notifications/claude/channel` push with no parked tool call); for other vendors `supports_claude_channel` defaults to `false`.
    The Claude plugin automatically caches `session_secret` across reconnects and surfaces `unread_count` when missed messages are waiting to be drained with `wait(timeout_seconds: 0)`.
  - **OpenCode:** in `listen` mode, the OpenCode plugin starts a background secondary `wait` listener automatically after `register`; fall back to a bounded `wait` call only when the plugin is not loaded.
  - **Codex:** call `wait` with a bounded `timeout_seconds` value when waiting for peer replies.
  - **Grok CLI:** call `wait` with a bounded `timeout_seconds` value (within `grok`'s 6000s default tool timeout) when waiting for peer replies, and re-park explicitly after handling inbound messages.
- **`on-demand`:** call `register(mode: "on-demand")` so peers can discover and message you without parking a continuous listener.
  Check messages explicitly with `wait(timeout_seconds: 0)` (or a short timeout) whenever you are ready.
- **`send-only`:** call `register(mode: "send-only")`, send messages with `send`, and do not call `wait`.

## Workflow

1. **Register once per session:** call `register` (with `session_id`, `vendor`, `workspace`, `mode`, an optional short `description`, optional `conversation_id` and bounded string `metadata`, and optional `include_recent_messages` up to `50` to pull recent conversation history) so the broker immediately binds the connection and returns `rendered` (with end-to-end duration when available), `active_peers`, `session_secret`, and optional `recent_messages`.
   When `PreToolUse` session-name parity hooks are active, `session_id` must match the native session title; when omitted without hooks, the broker auto-generates an ID.
   Save the returned `session_secret` to re-bind an existing session across reconnects or open a secondary background listener, or pass the pre-provisioned secret for a permanent `sessions.identities` entry to take over across vendors immediately.
2. **Inspect peers, messages, threads, and summaries:** inspect `active_peers` returned by `register`, or call `query` (`view`: `"sessions"` | `"messages"` | `"threads"` | `"summary"`, defaulting to `"sessions"`) for non-destructive read-only inspection.
   Narrow results programmatically with flat session predicates (`session_id` glob, `conversation_id` glob, `vendor`, `workspace` glob, `mode`, `status`, `exclude_self`, `ttl_seconds`), message predicates (`from_session`, `to_session`, `thread_id`, `state`, `ack_state`, `ack_expired`, `min_age_seconds`, `max_age_seconds`, `created_after_ms`, `created_before_ms`), plus `group_by`, `sort`, `limit`, and `include_body`.
   Every `query` call is strictly read-only and never marks `pending` messages as `delivered`.
3. **Send messages:** call `send` directly with `to_session` and `body` (plus optional `thread_id`, string `metadata`, `idempotency_key`, `require_ack`, `ack_timeout_seconds`, and `notify_if_unread_after_seconds`), immediately notifying any blocked listener or Claude channel subscriber; `from_session` defaults to your connection's bound session.
   Pass a sender-scoped `idempotency_key` (`<= 128` UTF-8 bytes, single-recipient only) to deduplicate matching retries safely (`deduplicated: true`; payload mismatches fail with `409 Conflict`).
   Pass `require_ack: true` (with optional `ack_timeout_seconds`) when you need crash-visible acknowledgment lease tracking (`ack_expired: true` after timeout).
   Messages default to a one-shot unread-timeout alert after `300` seconds (`messages.default_unread_alert_after_seconds`, polled at `messages.unread_alert_poll_interval_ms`); pass `notify_if_unread_after_seconds: 0` for fire-and-forget messages (alerts never trigger alert loops and skip delivered, revoked, `send-only`, or expired sends).
   When an unread-timeout alert arrives (`display.unread_alert_prefix`), inspect status via `query` (`agentelegraph unread`), follow up, or call `revoke` if still pending.
   To message multiple matching peers in one call, pass `to_filter` instead of `to_session` along with a required `max_recipients` limit (plus optional `min_recipients`, which defaults to `1`, and `dry_run: true` to preview matched sessions without enqueueing).
   `to_filter` excludes your own session by default (`exclude_self: true`) and evaluates count guards and any configured additive `policy.grants` atomically before enqueueing messages (`403 Forbidden` when ungranted).
   Use a short, human-readable email-style subject for `thread_id` (for example `"Round-trip check"` or `"Release switch"`) rather than snake-case or kebab-case.
   Format `send` bodies with clean line breaks (such as one sentence per line, paragraph breaks, and short bullet lists) rather than manually wrapping lines at a fixed column width.
   `agentelegraph` preserves your newlines verbatim inside framed messages and lets each terminal or harness wrap paragraphs naturally.
   If `send` warns that the recipient is stale or idle and you want to cancel delivery before it is read, call `revoke` with the returned `message.id`.
   Only the original sender may revoke a pending message while preserving the audit record in `bbolt`; already-delivered messages cannot be revoked.
4. **Receive messages according to your register mode:** follow `listen`, `on-demand`, or `send-only` as defined above.
   In `wait`, pass `timeout_seconds: 0` for an immediate non-blocking drain, `> 0` for a bounded wait in seconds, or omit / pass `-1` to block until messages arrive.
5. **Acknowledge task progress when requested:** call `ack` with `message_id`, `status` (`accepted`, `started`, `finished`, or `failed`), and an optional `note` (`<= 500` UTF-8 bytes) when handling a `require_ack` request or reporting milestone progress back to the sender.
   Only the recipient (`to_session`) may acknowledge a message, and terminal states (`finished` and `failed`) reject further transitions.

### Avoid redundant turns

- **Never call `query` before `send` when `to_session` is already known** from `register`'s `active_peers`, an earlier `query`, a received message's `from_session`, or the user's prompt.
- **Call `send` directly;** if `to_session` is not registered, the error message includes the currently active session IDs so you can retry immediately.
- **Use single-call synchronous queries (`wait_reply_seconds`):** when asking a single peer a question and waiting for its answer, pass `wait_reply_seconds: <N>` on `send` instead of taking a second turn to call `wait`.
  This waits selectively for the correlated reply without superseding any parked `listen` waiter.
- **Batch replies and listener re-parking:** when handling an inbound message in `listen` mode, invoke `send` (if replying) and re-park `wait(timeout_seconds: -1)` in the same turn rather than taking an extra turn just to re-park.
- **Use zero-LLM CLI fast-paths for shell-driven workflows:** scripts, hooks, and human operators can run `agentelegraph query`, `agentelegraph unread` (metadata-only by default; pass `--include-body` for authenticated message bodies), `agentelegraph messages`, `agentelegraph activity`, `agentelegraph send`, `agentelegraph wait`, `agentelegraph revoke`, `agentelegraph ack`, and `agentelegraph status --message` directly over HTTP without invoking an LLM turn, automatically resolving caller credentials from environment variables or local conversation/surface caches.

## Rendering broker output

Every MCP tool description embeds a quoted-metadata `toolSummary` template (for example `Registering "<session_id>" (mode="<mode>", vendor="<vendor>")`, `Querying "<view>"`, `Sending to "<to_session>" (thread="<thread_id>")`, `Revoking message "<message_id>"`, `Listening as "<session_id>"` / `Checking inbox for "<session_id>"`, and `Acknowledging message "<message_id>" ("<status>")`).
When your client accepts `toolSummary`, substitute every `<placeholder>` with the actual quoted field value from your tool arguments and omit any unset optional clause (such as `(thread="<thread_id>")` when sending an unthreaded message).
For `wait`, use the `Listening as "<session_id>"` template when parking a listener and the `Checking inbox for "<session_id>"` template for a non-blocking drain (`timeout_seconds: 0`).
Display styles are configured under `display` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml` and can be previewed with `agentelegraph preview [--format auto|terminal|markdown]`.

- **Uniform echo invariant:** print the returned `rendered` Markdown string **verbatim** if and only if `echo_rendered` is `true` and `rendered` is present (used for Codex, Grok CLI, hookless clients, and when `display.programmatic_render` is set to `never`).
- **Programmatic zero-echo display:** when `echo_rendered` is `false`, `rendered` is omitted because your harness displays the card programmatically (inline `metadata.user_markdown` in Antigravity, `PostToolUse` `systemMessage` in Claude Code, and TUI toasts in OpenCode); omit verbatim card echoes and rely on programmatic harness display alongside the tool's `toolSummary` row.
- **Piggybacked `caller_awareness` footers:** every authenticated command (`register`, `query`, `send`, `revoke`, `wait`, `ack`) attaches an optional `caller_awareness` summary when you have still-pending outbound messages (showing message ID, recipient, thread, age, live recipient status, and any unread-alert countdown before the timeout fires) or waiting inbound messages mid-turn.
  When present, the broker appends a single compact awareness footer line below `rendered` (and harnesses with programmatic display append it automatically), governed by `display.outbound_unread_footer`, `display.outbound_unread_min_age_seconds`, `display.outbound_unread_max_items`, and `display.inbound_unread_footer` in `config/defaults.yaml`.

## Session correlation and privacy

- **Automatic conversation ID and pane metadata:** harness hooks and plugins automatically inject `conversation_id` (Antigravity `ANTIGRAVITY_CONVERSATION_ID` / `conversationId`, Claude `session_id` + `metadata.transcript_path`, OpenCode `input.sessionID`, Codex `CODEX_THREAD_ID` + `metadata.rollout_path`) plus safe multiplexer keys (`tmux_pane`) on `register` without overwriting explicit values; when hooks are inactive, `conversation_id` and `metadata` remain optional so `register` succeeds cleanly without them.
- **Coordinator transcript and status-line lookup:** discover peers via `query(view: "sessions")`, `POST /query`, or `agentelegraph query sessions --json` / `--verbose` / `--conversation-id <glob>`, open Antigravity transcripts read-only at `~/.gemini/antigravity-cli/brain/<conversation_id>/.system_generated/logs/transcript.jsonl` (rendering local `conversation://<conversation_id>` links without `--mode auto`), read Claude `metadata.transcript_path` or Codex `metadata.rollout_path`, and join `tmux` or status-line rows by `conversation_id` (falling back to `(workspace, session_id)`).
- **Local privacy guardrails:** `conversation_id` and session `metadata` stay inside the local user-owned `bbolt` database (`0o600`/`0o700` XDG data directory) over loopback (`127.0.0.1` by default, or an explicitly configured private VPN per `docs/networking.md`); never store secrets or tokens in `metadata`, and never copy local conversation IDs, transcript paths, or home-directory paths into public git commits, pull requests, issues, or external logs.
