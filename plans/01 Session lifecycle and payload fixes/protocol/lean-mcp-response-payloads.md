---
state: implemented
needs: []
touches:
  - src/protocol/mcp.rs
  - src/broker/send.rs
  - src/broker/wait.rs
  - src/broker/tests/send.rs
  - src/broker/tests/wait.rs
  - src/server/mcp.rs
  - src/hooks/claude/post_wait.rs
  - plugins/harnesses/opencode/agentelegraph.ts
  - skills/agentelegraph/SKILL.md
observed-commit: 48307bb
---

# Lean MCP response payloads for send and wait

## Observed state

`send_message` and `wait_for_message` MCP tool responses duplicate full message bodies multiple times inside a single JSON tool result, triggering Antigravity CLI tool-output truncation on ~5–8 KB messages or ~21 KB batches:

- In `src/protocol/mcp.rs` and `src/broker/wait.rs`, `WaitForMessageResponse` serializes every delivered message's full `body` three times:
  1. `messages: Vec<MessageRecord>` (structured records with full `body`),
  2. `rendered: Option<String>` (Markdown-formatted cards containing full `body`), and
  3. `rendered_plain: Option<String>` (plain-text cards containing full `body`, currently read only by `plugins/harnesses/opencode/agentelegraph.ts`, which already falls back to `envelope.messages.map(formatInboundPlain).join("\n")` when `rendered_plain` is absent).
- In `src/protocol/mcp.rs` and `src/broker/send.rs`, `SendMessageResponse` serializes the full outbound `body` twice for single-recipient sends (`message.body` and `rendered`) and `N + 1` times for filtered multi-recipient sends (`deliveries[0..N].message.body` and `rendered`), even though the caller just supplied `body` in the tool arguments.
- `src/hooks/claude/post_wait.rs` reads structured `messages[].{id, from_session, thread_id, body}` from `wait_for_message` and does not read `rendered_plain`.

## Desired state

- `WaitForMessageResponse` eliminates 3× body duplication while preserving both machine-readable metadata and harness display fidelity:
  - `rendered_plain` is omitted by default (leaving `plugins/harnesses/opencode/agentelegraph.ts` to format plain toast text locally via its existing `formatInboundPlain` fallback, or opting in only when explicitly requested).
  - Inbound message bodies are not duplicated across both `messages[].body` and `rendered` when a single canonical representation suffices: structured `messages` items carry compact metadata (`id`, `from_session`, `to_session`, `thread_id`, `metadata`, `status`, `created_at`) plus `body` only when `rendered` is absent (or `rendered` carries the formatted card once while `messages` carries metadata, verified against `src/hooks/claude/post_wait.rs` and `plugins/harnesses/opencode/agentelegraph.ts` so neither harness loses access to inbound message text).
- `SendMessageResponse` never echoes the full outbound `body` back inside `message` or `deliveries[].message` (nor repeats the full outbound `body` inside `rendered` when a concise delivery confirmation header with `id`, `to_session`, `thread_id`, `recipient_status`, and optional `recipient_warning` suffices), reducing `send_message` payload size to O(metadata) regardless of message body length or recipient fan-out.
- The flat Draft 2020-12 MCP tool catalog in `src/protocol/mcp.rs` remains within its compact byte caps with zero `$defs`, `$ref`, `oneOf`, or `anyOf` regressions.
- **Continuity with [04 Uniform query and outbound status](../../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md):** `CommandEnvelope<T>` and the consolidated `send` / `wait` responses preserve this lean-payload invariant so introducing piggybacked `caller_awareness` never reintroduces duplicate message bodies or `rendered_plain` bloat.

## Transition

- Audit all consumers of `SendMessageResponse` and `WaitForMessageResponse` across `src/`, `tests/`, `src/hooks/claude/post_wait.rs`, `plugins/harnesses/opencode/agentelegraph.ts`, and `skills/agentelegraph/SKILL.md` to confirm every required field.
- Update `WaitForMessageResponse` (`src/protocol/mcp.rs` and `src/broker/wait.rs`) to stop emitting `rendered_plain` by default and remove duplicate full-body serialization between `messages` and `rendered` while updating `src/hooks/claude/post_wait.rs` and `plugins/harnesses/opencode/agentelegraph.ts` to match the single-body contract cleanly.
- Update `SendMessageResponse` (`src/protocol/mcp.rs` and `src/broker/send.rs`) to return lean delivery summaries (`id`, `from_session`, `to_session`, `thread_id`, `status`, `created_at`, `pushed_via_claude_channel`, `recipient_status`, `recipient_last_seen_at`, `recipient_warning`) and a concise `rendered` confirmation without echoing the caller's full outbound `body` back.
- Add payload-size regression tests in `src/broker/tests/send.rs` and `src/broker/tests/wait.rs` asserting that sending or receiving an 8 KB message (and a multi-recipient or multi-message batch) serializes the body at most once in `wait_for_message` and zero extra times in `send_message`, keeping total serialized JSON well under truncation thresholds.
- Update `skills/agentelegraph/SKILL.md` if any response-field guidance references removed duplicate fields, and run `cargo test` and `cargo clippy --all-targets --all-features -- -D warnings`.
