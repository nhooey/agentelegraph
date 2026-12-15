---
state: implemented
needs:
  - http-registration-and-client
  - synchronous-send-and-reply
touches:
  - src/protocol/http.rs
  - src/server/http.rs
  - src/client/mod.rs
  - src/cli/mod.rs
  - src/cli/send.rs
  - src/cli/wait.rs
  - src/cli/revoke.rs
  - src/hooks/antigravity/mod.rs
  - src/cli/hook/antigravity.rs
  - plugins/harnesses/antigravity/hooks.json
  - nix/harness-permissions.nix
  - skills/agentelegraph/SKILL.md
observed-commit: dfa6202
---

# Loopback HTTP write endpoints, CLI fast-paths, and batched re-park guardrails

## Observed state

`src/server/http.rs` and `BrokerClient` (`src/client/mod.rs`) expose no HTTP endpoints for sending, waiting for, or revoking messages, and `src/cli/mod.rs` has no `send`, `wait`, or `revoke` subcommands.
Human users, coordinators, and shell scripts therefore cannot send a peer message, ask a synchronous peer question, or drain an inbox without invoking an LLM turn over MCP.
Although `skills/agentelegraph/SKILL.md` advises agents in `listen` mode to batch replies (`send_message`) and listener re-parking (`wait_for_message(timeout_seconds: -1)`) in the same turn, no harness guardrail catches a `listen`-mode agent that finishes an inbound-message turn without re-parking its listener.

## Desired state

- **Loopback HTTP write and wait endpoints (clean boundary with Plan `04`):**
  - `src/server/http.rs`, `src/protocol/http.rs`, and `BrokerClient` (`src/client/mod.rs`) expose loopback endpoints for authenticated write and wait operations while leaving `POST /query` and `agentelegraph query` / `messages` / `unread` strictly to [Uniform query and outbound status](../../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md):
    - `POST /messages/send`: delegates to `BrokerService::send_message` (supporting `to_session`, `to_filter`, `dry_run`, and `wait_reply_seconds`).
    - `POST /messages/wait`: delegates to `BrokerService::wait_for_message` with request-drop cancellation.
    - `POST /messages/revoke`: delegates to `BrokerService::revoke_message`.
- **Zero-LLM CLI fast-paths:**
  - `agentelegraph send` (`src/cli/send.rs`): accepts `<to_session>` (or `--to-filter` facets + `--max-recipients` / `--min-recipients`), `<body>` (or `--stdin`), `--thread <subject>`, `--wait-reply <seconds>`, `--from <session_id>`, `--secret <secret>`, `--dry-run`, and `--json`, resolving caller identity and `session_secret` automatically from environment or local surface/conversation caches (`src/hooks/antigravity/state_cache.rs` / Claude secrets store) when omitted, and rendering terminal-formatted confirmations (and correlated replies when `--wait-reply` is set) in zero LLM turns.
  - `agentelegraph wait` (`src/cli/wait.rs`): accepts `--session <id>`, `--timeout <seconds>` (default `0` non-blocking drain in scripts, or `-1` / `> 0` for blocking waits), `--secret <secret>`, and `--json`, rendering terminal-formatted inbound cards or JSON in zero LLM turns.
  - `agentelegraph revoke` (`src/cli/revoke.rs`): accepts `<message_id>`, `--from <session_id>`, `--secret <secret>`, and `--json` to revoke unread messages in zero LLM turns.
  - `nix/harness-permissions.nix` includes read/write allowlist entries for `agentelegraph send`, `agentelegraph wait`, and `agentelegraph revoke` alongside the other broker CLI subcommands.
- **Single-turn batched reply and listener re-park discipline:**
  - `skills/agentelegraph/SKILL.md` reinforces single-turn batched `send_message` + `wait_for_message(timeout_seconds: -1)` execution, single-call `send_message(..., wait_reply_seconds: N)` for synchronous peer queries, and zero-LLM CLI fast-paths for shell-driven workflows.
  - An opt-in, strictly guarded Antigravity `Stop` hook handler checks whether a `listen`-mode session stopped with `terminationReason == "NO_TOOL_CALL"`, `fullyIdle == true`, and `continuationActive == false` while lacking an active listener on the broker (`GET /sessions` / `POST /query`), emitting `{"decision": "continue", "reason": "Re-park wait_for_message(timeout_seconds: -1) to remain in listen mode."}` at most once per turn and never interfering with `USER_CANCELED`, `ERROR`, `on-demand`, `send-only`, or explicit user stop requests.

## Transition

- Add `POST /messages/send`, `POST /messages/wait`, and `POST /messages/revoke` handlers in `src/server/http.rs`, shared DTOs in `src/protocol/http.rs`, and client methods in `src/client/mod.rs`.
- Implement `src/cli/send.rs`, `src/cli/wait.rs`, and `src/cli/revoke.rs` with local credential-cache resolution and register `Command::Send`, `Command::Wait`, and `Command::Revoke` in `src/cli/mod.rs`.
- Add the guarded Antigravity `Stop` listener-park check in `src/hooks/antigravity/` and `src/cli/hook/antigravity.rs`, gated behind configuration so `on-demand` / `send-only` / canceled turns never trigger continuations.
- Update `nix/harness-permissions.nix` and `skills/agentelegraph/SKILL.md`.
- Add HTTP, CLI argument/rendering, credential-resolution, and guarded `Stop`-hook unit and integration tests.
