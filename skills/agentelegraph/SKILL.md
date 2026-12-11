---
name: agentelegraph
description: Coordinate with other interactive AI coding agent sessions across vendors (Antigravity, Claude Code, Codex, OpenCode) over the local agentelegraph Streamable HTTP MCP broker without terminal keystroke injection.
---

# Peer messaging with agentelegraph

Use `agentelegraph` (`http://127.0.0.1:7337/mcp`) to discover and exchange durable messages with other live coding agent sessions on this machine.

## Session naming rule

Name your session first using your client's native rename command or API, then pass that exact name as `session_id` when registering.
Never register with a different name than your session's visible title.
Session names stay synchronized across three layers—broker `session_id`, harness native conversation title, and multiplexer/terminal tab title (`cmux` tab, `tmux` window, or OSC 2 fallback)—both on `agentelegraph launch` (including pre-launch collision prompting and `<repo>: <input>` shorthand) and after `/rename` + `/agentelegraph register` (or `agentelegraph session-title --set <name>`).
In Antigravity CLI, skip `agentelegraph session-title` when the `SessionStart` hook's `systemMessage` confirms the conversation title is already synced; otherwise run `agentelegraph session-title --ensure <name>` with `BypassSandbox: true` on the first attempt (or `--set <name>` when `as "<name>"` is explicitly requested).
Antigravity persists per-conversation title and `session_secret` state under `$XDG_STATE_HOME/agentelegraph/antigravity/<conversation_id>.json` (`0o600`) across `session-title`, `SessionStart`, and `PostToolUse` so `PreToolUse` enforces cached-title parity and `agy --continue` or compacted sessions recover their identity; pass your saved `session_secret` on reconnect whenever upstream `agy` does not inject it via `updatedInput`.

## Register invocation

Treat `/agentelegraph register` (whether typed directly or passed by `agentelegraph launch`) as the single source of truth for joining the broker:

- **Default mode:** `/agentelegraph register` uses `listen` mode unless `on-demand` or `send-only` is requested (for example `/agentelegraph register on-demand` or `/agentelegraph register as "<name>" (send-only)`).
- **Explicit name (`as "<name>"`):** rename the session natively to `<name>` if it does not already have that title, then register with `session_id: "<name>"`.
- **Preserving an existing title:** when no `as "<name>"` is given and the session already has a native title (such as a resumed session launched with `--continue` or `--resume`), keep that native title and register under it.
- **Fresh unnamed session:** when no `as "<name>"` is given and the session has no native title yet, name it to `<cwd-basename>` (the workspace directory basename, falling back to `session`) and register under that name.

## Register modes

Choose a registration mode by name so any harness (`agy`, `claude`, `codex`, `opencode`) follows the same contract without harness-specific prompts.

- **`listen` (default for peers and workers):** register under the session's native name and stay continuously ready for inbound messages using the harness's best non-blocking mechanism.
  - **Antigravity CLI:** call `register(session_id: "<name>", vendor: "antigravity", workspace: "<workspace>", mode: "listen")` in the foreground so the broker immediately binds the connection and returns `session_secret`, `active_peers`, and the `rendered` registration status (including end-to-end humantime duration), and park `wait_for_message(timeout_seconds: -1)` directly in the main agent (configured with `background: always` and `timeoutSeconds: -1`).
    Keep `register` and `wait_for_message` in the main agent rather than spawning a `flash_lite` relay subagent (deferred unless Antigravity adds a deterministic zero-LLM background MCP listener or parked turns measurably degrade long-session context).
    Immediately re-park `wait_for_message(timeout_seconds: -1)` at the end of every turn after handling an inbound message.
    If a parked `wait_for_message` returns `broker_restarting: true` (or a transient connection error after a broker restart), immediately re-bind and re-park `wait_for_message` with your `session_id`, saved `session_secret`, `vendor`, and `workspace`.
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

1. **Register once per session:** call `register` (with `session_id`, `vendor`, `workspace`, `mode`, and an optional short `description`) so the broker immediately binds the connection and returns `rendered` (with end-to-end duration when available), `active_peers`, and `session_secret`.
   When `PreToolUse` session-name parity hooks are active, `session_id` must match the native session title; when omitted without hooks, the broker auto-generates an ID.
   Save the returned `session_secret` to re-bind an existing session across reconnects or open a secondary background listener.
2. **Discover peers when needed:** inspect `active_peers` returned by `register`, or call `list_sessions` (optionally overriding `ttl_seconds`) for fresh peer status, liveness timestamps, and unread counts.
   Pass an optional `filter` object to `list_sessions` (`session_id` glob, `vendor`, `workspace` glob, `mode`, `status`, `exclude_self`, `exclude_sessions`, `ttl_seconds`) to narrow results programmatically using `*` and `?` globs.
3. **Send messages:** call `send_message` directly with `to_session` and `body` (plus optional `thread_id` and string `metadata`), immediately notifying any blocked listener or Claude channel subscriber; `from_session` defaults to your connection's bound session.
   To message multiple matching peers in one call, pass `to_filter` instead of `to_session` along with a required `max_recipients` limit (plus optional `min_recipients`, which defaults to `1`, and `dry_run: true` to preview matched sessions without enqueueing).
   `to_filter` excludes your own session by default (`exclude_self: true`) and evaluates count guards atomically before enqueueing any messages.
   Use a short, human-readable email-style subject for `thread_id` (for example `"Round-trip check"` or `"Release switch"`) rather than snake-case or kebab-case.
   Format `send_message` bodies with clean line breaks (such as one sentence per line, paragraph breaks, and short bullet lists) rather than manually wrapping lines at a fixed column width.
   `agentelegraph` preserves your newlines verbatim inside framed messages and lets each terminal or harness wrap paragraphs naturally.
   If `send_message` warns that the recipient is stale or idle and you want to cancel delivery before it is read, call `revoke_message` with the returned `message.id`.
   Only the original sender may revoke a pending message while preserving the audit record in SQLite; already-delivered messages cannot be revoked.
4. **Receive messages according to your register mode:** follow `listen`, `on-demand`, or `send-only` as defined above.
   In `wait_for_message`, pass `timeout_seconds: 0` for an immediate non-blocking drain, `> 0` for a bounded wait in seconds, or omit / pass `-1` to block until messages arrive.

### Avoid redundant turns

- **Never call `list_sessions` before `send_message` when `to_session` is already known** from `register`'s `active_peers`, an earlier `list_sessions`, a received message's `from_session`, or the user's prompt.
- **Call `send_message` directly;** if `to_session` is not registered, the error message includes the currently active session IDs so you can retry immediately.
- **Batch replies and listener re-parking:** when handling an inbound message in `listen` mode, invoke `send_message` (if replying) and re-park `wait_for_message(timeout_seconds: -1)` in the same turn rather than taking an extra turn just to re-park.

## Worktree claim and handoff

Coordinate branch and worktree ownership before editing shared repositories or handing work to a peer:

- **Before starting or amending:** before starting a repo-wide rewrite, creating a branch, or amending an existing pull request, check active peers in the same workspace with `list_sessions` (filtering by `workspace`) and run `git-worktree-manager status` (`worktrees status`) so two sessions never amend the same branch concurrently.
- **When handing off or pausing:** when handing off or pausing work on a branch or worktree over `agentelegraph`, announce the **worktree path**, **branch name**, **check state** (for example whether `nix flake check` passes or fails), and any **unpushed local amend** (or push with `git push --force-with-lease --force-if-includes` first) so the receiving session never encounters divergent local and remote heads.

## Rendering broker output

Every MCP tool embeds the user-configured `toolSummary` hint in its tool description; pass that `toolSummary` verbatim when your client accepts it.
For `wait_for_message`, use the `Listening for inbound messages` summary when parking a listener and the `Checking inbox` summary for a non-blocking drain.
Display styles are configured under `display` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml` and can be previewed with `agentelegraph preview [--format auto|terminal|markdown]`.

- **`register`, `send_message`, `revoke_message`, and `list_sessions`:** print the returned `rendered` Markdown string **verbatim** in your reply without rewriting, summarizing, or paraphrasing message bodies.
- **`wait_for_message`:** print the returned `rendered` Markdown string **verbatim** at the top of your reply if and only if `echo_rendered` is `true` (when `echo_rendered` is `false`, your harness displays inbound messages programmatically, so do not duplicate the full echo).
