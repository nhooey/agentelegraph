---
state: implemented
needs:
  - register-and-discovery-api
  - auto-inject-conversation-id
touches:
  - README.md
  - docs/cli-and-mcp.md
  - skills/agentelegraph/SKILL.md
  - src/broker/tests/alerts.rs
  - tests/integration/e2e_broker/sessions.rs
observed-commit: c308a2f
---

# Coordinator transcript correlation, status-line integration, and privacy guardrails

## Observed state

Before this leaf, the `register`, `query`, `POST /query`, and harness hook auto-injection paths exposed `conversation_id` and session `metadata` in code, yet user-facing documentation (`README.md`, `docs/cli-and-mcp.md`, and `skills/agentelegraph/SKILL.md`) did not document the schema, transcript resolution paths, `cmux` / status-line join contract, or local privacy guardrails.
In addition, `src/broker/`, `src/server/`, and `src/storage/` lacked a documented `tracing` privacy audit and `tests/integration/e2e_broker/sessions.rs` did not exercise Antigravity `PreToolUse` hook injection through live broker registration, `POST /query` / MCP `query` discovery, and relative transcript path resolution.

## Desired state

- **Deterministic coordinator transcript inspection:** given a peer returned by MCP `query` (`view: "sessions"`), HTTP `POST /query`, or `agentelegraph query sessions --json`, a local coordinator can:
  - Resolve an Antigravity peer's transcript path directly as `~/.gemini/antigravity-cli/brain/<conversation_id>/.system_generated/logs/transcript.jsonl` (using `$HOME` or the configured app-data directory) for read-only inspection without granting `--mode auto` or cross-repo write access.
  - Resolve Claude Code or Codex transcripts directly when `metadata.transcript_path` or `metadata.rollout_path` is reported by the local peer.
  - Render clickable `conversation://<conversation_id>` links in local coordinator summaries and status updates.
- **Multiplexer and status-line correlation:** `agentelegraph query sessions --json` (alongside `--verbose` and `--conversation-id <glob>`) exposes `session_id`, `vendor`, `workspace`, `conversation_id`, and `metadata` in a stable schema so `cmux` pane inventories and status-line tools can join live broker liveness and unread counts onto each local agent conversation deterministically by `conversation_id` (falling back to `(workspace, session_id)` when `conversation_id` is absent).
- **Local privacy and safety contract:**
  - `conversation_id` and session `metadata` live strictly inside the local user-owned SQLite database (`0o600` / `0o700` XDG data directory) and are served only over loopback (`127.0.0.1` by default) or a private Tailscale/WireGuard VPN explicitly configured per `docs/networking.md`.
  - `README.md`, `docs/cli-and-mcp.md`, and `skills/agentelegraph/SKILL.md` state explicitly that local conversation IDs, transcript paths, and home-directory paths must never be copied into public git commits, pull requests, issues, or external logs.
  - Broker logs (`tracing`) across `src/broker/`, `src/server/`, and `src/storage/` do not dump arbitrary session `metadata` values or `session_secret` values at `INFO` level, avoiding accidental leakage into shared diagnostic logs.

## Transition

- Document the `conversation_id` and session `metadata` contract, automatic harness injection and hookless fallback, Antigravity `transcript.jsonl` / `conversation://<id>` resolution pattern, `cmux` / status-line join keys, and local privacy guardrails in `README.md`, `docs/cli-and-mcp.md`, and `skills/agentelegraph/SKILL.md`.
- Audit `tracing` statements across `src/broker/`, `src/server/`, and `src/storage/` to verify session `metadata` values and `session_secret`s are omitted from `INFO`-level logs.
- Add an end-to-end integration test in `tests/integration/e2e_broker/sessions.rs` simulating an Antigravity worker running its `PreToolUse` hook with injected `ANTIGRAVITY_CONVERSATION_ID` and safe multiplexer pane metadata, registering via `POST /sessions/register`, and a coordinator discovering peers via `POST /query` and MCP `query` (exact and glob `conversation_id` filters) and resolving relative transcript paths cleanly without hardcoded user home paths.
