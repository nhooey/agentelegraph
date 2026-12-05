---
state: implemented
touches: [src/hooks/, src/main.rs, src/lib.rs]
observed-commit: 815150a
---

# Session name hooks

## Observed state

`agentelegraph` exposes `serve` and `config show` subcommands, with no `hook` subcommand to enforce native session-name parity before `register` calls.

## Desired state

- `agentelegraph hook claude-pre-register` reads Claude Code `PreToolUse` JSON from stdin, locates the latest `custom-title` entry in `transcript_path`, and denies `register` when no custom title is set or when `tool_input.session_id` does not match it.
- `agentelegraph hook antigravity-pre-register` reads Antigravity `PreToolUse` JSON from stdin, queries local `ConversationService/GetConversation` using `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and `ANTIGRAVITY_CONVERSATION_ID`, ensures a `title` is set (updating via `UpdateConversation` when requested), and denies `register` when `session_id` diverges from `title`.
- `agentelegraph hook codex-check-session` checks the active Codex session metadata under `$CODEX_HOME/sessions/` and reports whether `session_id` matches the recorded session name.
- Pure parsing and comparison logic lives in `src/hooks/` with typed errors, `#![forbid(unsafe_code)]`, and unit tests using fixture transcripts and mock HTTP responses.

## Transition

- Create `src/hooks/mod.rs`, `src/hooks/claude.rs`, `src/hooks/antigravity.rs`, and `src/hooks/codex.rs` separating pure payload/transcript parsing from HTTP and filesystem I/O.
- Add `Hook` subcommands (`claude-pre-register`, `antigravity-pre-register`, `codex-check-session`) to `src/main.rs`.
- Add unit tests covering matching titles, missing titles, mismatched `session_id`, and malformed hook stdin payloads.
