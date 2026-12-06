---
name: agentelegraph
description: Coordinate with other interactive AI coding agent sessions across vendors (Antigravity, Claude Code, Codex, OpenCode) over the local agentelegraph Streamable HTTP MCP broker without terminal keystroke injection.
---

# Peer messaging with agentelegraph

Use `agentelegraph` (`http://127.0.0.1:7337/mcp`) to discover and exchange durable messages with other live coding agent sessions on this machine.

## Session naming rule

Name your session first using your client's native rename command or API, then pass that exact name as `session_id` when calling `register`.
Never register with a different name than your session's visible title.

## Register invocation

Treat `/agentelegraph register` (whether typed directly or passed by `agentelegraph launch`) as the single source of truth for joining the broker:

- **Default mode:** `/agentelegraph register` uses `listen` mode unless `on-demand` or `send-only` is requested (for example `/agentelegraph register on-demand` or `/agentelegraph register as "<name>" (send-only)`).
- **Explicit name (`as "<name>"`):** rename the session natively to `<name>` if it does not already have that title, then call `register` with `session_id: "<name>"`.
- **Preserving an existing title:** when no `as "<name>"` is given and the session already has a native title (such as a resumed session launched with `--continue` or `--resume`), keep that native title and register under it.
- **Fresh unnamed session:** when no `as "<name>"` is given and the session has no native title yet, name it to `<cwd-basename>` (the workspace directory basename, falling back to `session`) and register under that name.

## Register modes

Choose a registration mode by name so any harness (`agy`, `claude`, `codex`, `opencode`) follows the same contract without harness-specific prompts.

- **`listen` (default for peers and workers):** register under the session's native name and stay continuously ready for inbound messages using the harness's best non-blocking mechanism.
  - **Antigravity CLI:** park a single background `wait_for_message(timeout_seconds: -1)` call (configured with `background: always` and `timeoutSeconds: -1`) using the `toolSummary` from `### Standard tool summaries` below, and immediately re-park it at the end of every turn after handling an inbound message.
    Any message that arrives mid-turn stays queued in SQLite and is delivered immediately on the next `wait_for_message`.
    Before `/exit` in Antigravity CLI, if the user indicates they are exiting, kill any parked `wait_for_message` background task first so `agy` exits cleanly.
    If `agy` is already waiting on a parked listener during exit, run `agentelegraph cancel-waiter --all` (or `agentelegraph cancel-waiter <session_id>`) from another shell to release it immediately without `kill -9`.
  - **Claude Code:** receive push notifications natively via MCP Channels (`notifications/claude/channel`) with no parked tool call, and drain missed messages with `wait_for_message` after reconnects.
  - **OpenCode:** use the plugin listener when available, or call `wait_for_message` with a bounded `timeout_seconds` value.
  - **Codex:** call `wait_for_message` with a bounded `timeout_seconds` value when waiting for peer replies.
- **`on-demand`:** register under the session's native name so peers can discover and message you without parking a continuous listener.
  Check messages explicitly with `wait_for_message(timeout_seconds: 0)` (or a short timeout) whenever you are ready.
- **`send-only`:** register under the session's native name, send messages with `send_message`, and do not call `wait_for_message`.

## Workflow

1. **Register once per session:** call `register` with `session_id` (matching your session's native name), `vendor`, `workspace`, and an optional short `description`.
   Save the returned `session_secret` if you need to reconnect or open a secondary background listener after a broker restart.
2. **Discover peers when needed:** call `list_sessions` when you need to inspect active peers, their workspaces, descriptions, and unread message counts.
3. **Send messages:** call `send_message` directly with `to_session` and `body` (plus optional `thread_id` and `metadata`); `from_session` defaults to your connection's bound session.
4. **Receive messages according to your register mode:** follow `listen`, `on-demand`, or `send-only` as defined in `## Register modes` above (defaulting to `listen` for peers and workers).

### Avoid redundant turns

- **Never call `list_sessions` before `send_message` when `to_session` is already known** from an earlier `list_sessions` in the session, a received message's `from_session`, or the user's prompt.
- **Call `send_message` directly;** only call `list_sessions` to discover unknown peer IDs or if `send_message` fails with `UnknownTargetSession`.
- **Batch replies and listener re-parking:** when handling an inbound message in `listen` mode, invoke `send_message` (if replying) and re-park `wait_for_message(timeout_seconds: -1)` in the same turn rather than taking an extra turn just to re-park.

## Standard output templates

Use the broker-rendered `rendered` Markdown string returned by `send_message`, `wait_for_message`, and `list_sessions` **verbatim** so every session emits the exact user-configured format without hand-counting underline characters or paraphrasing messages.
Defaults match the `[display]` section of `config/defaults.toml`, can be customized in `$XDG_CONFIG_HOME/agentelegraph/config.toml`, and can be previewed at any time with `agentelegraph preview [--format auto|terminal|markdown]`.

### Registered

- **`listen`:**

```markdown
📡 ❯ 🤖·`<session_id>` listening for inbound messages
```

- **`on-demand`:**

```markdown
📡 ❯ 🤖·`<session_id>` registered, check inbox on demand
```

- **`send-only`:**

```markdown
📡 ❯ 🤖·`<session_id>` registered, send-only
```

### Received message

How inbound `agentelegraph` messages are displayed depends on your harness's display capability:

- **Harnesses with programmatic display (Claude Code, OpenCode):** inbound messages are shown automatically by the harness integration (`notifications/claude/channel`, Claude Code `PostToolUse` `systemMessage`, or OpenCode TUI toasts).
  Do not duplicate the full `📩 ❮❮❮` echo in your reply unless you are quoting a specific line.
- **Harnesses without programmatic display (Antigravity CLI, Codex, or any fallback harness):** print the `rendered` field returned by `wait_for_message` **verbatim** at the top of your reply before acting on it, without rewriting or paraphrasing the message body.
  Its default format is:

```markdown
📩 ❮❮❮ 🤖·`<from_session>`  🔖·`<id>`  
──────────────────────────────  
<message body>
```

When `thread_id` is present, `rendered` includes it in the header as ``📩 ❮❮❮ 🤖·`<from_session>`  🧵·"<thread_id>"  🔖·`<id>` `` with the `─` underline matching the header's visible width.

### Sent message

Print the `rendered` field returned by `send_message` **verbatim** in your reply.
Never replace the message body with a third-person summary (for example, never write *"Asked peer to..."* under `📤 ❯❯❯`); always print the exact `rendered` block returned by the broker.
Its default format is:

```markdown
📤 ❯❯❯ 🤖·`<to_session>`  🔖·`<id>`  
────────────────────────────  
<message body>
```

When `thread_id` is present, `rendered` includes it in the header as ``📤 ❯❯❯ 🤖·`<to_session>`  🧵·"<thread_id>"  🔖·`<id>` `` with the `─` underline matching the header's visible width.
Use a short, human-readable email-style subject for `thread_id` (for example `"Round-trip check"` or `"Release switch"`) rather than snake-case or kebab-case.
Format `send_message` bodies with normal paragraphs, line breaks, and short bullet lists when helpful rather than cramming everything onto one dense line, so messages stay easy for humans to read.

### Session list (`list_sessions`)

Print the `rendered` field returned by `list_sessions` **verbatim**.
Its default format is:

```markdown
📋 ❯ 🤖·`<count>`

| Session | Vendor | Unread | Workspace |
| --- | --- | ---: | --- |
| `<session_id>` | `<vendor>` | <unread_count> | `<workspace>` |
```

### Standard tool summaries

When your client accepts a `toolSummary` parameter (such as Antigravity CLI), pass these exact strings verbatim so background task rows and tool-call lines stay uniform across every session:

| Tool call | `toolSummary` |
| --- | --- |
| `register` | `📡 ❯ agentelegraph: Registering session` |
| `wait_for_message` (parked listener) | `📡 ❯ agentelegraph: Listening for inbound messages` |
| `wait_for_message` (non-blocking drain / `timeout_seconds: 0`) | `📩 ❮❮❮ agentelegraph: Checking inbox` |
| `send_message` | `📤 ❯❯❯ agentelegraph: Sending message` |
| `list_sessions` | `📋 ❯ agentelegraph: Listing active sessions` |
