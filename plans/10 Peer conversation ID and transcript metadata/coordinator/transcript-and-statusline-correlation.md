---
state: proposed
needs:
  - register-and-discovery-api
  - auto-inject-conversation-id
touches:
  - docs/
  - README.md
  - skills/agentelegraph/SKILL.md
  - tests/e2e_broker/
observed-commit: 9c9f6b6
---

# Coordinator transcript correlation, status-line integration, and privacy guardrails

## Observed state

Parent coordinators running across multi-repo workspaces cannot determine a worker's Antigravity `conversation_id` or peer harness transcript location from `agentelegraph` `list_sessions` output.
Inspecting a worker's progress or linking its conversation currently requires manual copy-pasting, ad-hoc filesystem scanning, or granting broad cross-repo write access (`--mode auto`), and there is no documented contract for correlating `cmux` panes or `agentree-statusline` rows with `agentelegraph` sessions or guarding conversation IDs against accidental public leakage.

## Desired state

- **Deterministic coordinator transcript inspection:** given a peer returned by `list_sessions` (or `04`'s `query` sessions view / `agentelegraph sessions --json`), a local coordinator can:
  - Resolve an Antigravity peer's transcript path directly as `~/.gemini/antigravity-cli/brain/<conversation_id>/.system_generated/logs/transcript.jsonl` (using the local user's home or app-data directory) for read-only inspection without granting `--mode auto` or cross-repo write access.
  - Resolve Claude Code or Codex transcripts directly when `metadata.transcript_path` or `metadata.rollout_path` is reported by the local peer.
  - Render clickable `conversation://<conversation_id>` links in local coordinator summaries and status updates.
- **Multiplexer and status-line correlation:** `agentelegraph sessions --json` exposes `session_id`, `vendor`, `workspace`, `conversation_id`, and `metadata` in a stable schema so `cmux` pane inventories and `agentree-statusline` rows can join live broker liveness and unread counts onto each local agent conversation deterministically by `conversation_id` (falling back to `(workspace, session_id)` when `conversation_id` is absent).
- **Local privacy and safety contract:**
  - `conversation_id` and session `metadata` live strictly inside the local user-owned SQLite database (`0o600` / `0o700` XDG data directory) and are served only over loopback (`127.0.0.1` by default) or a private Tailscale/WireGuard VPN explicitly configured per `docs/networking.md`.
  - `README.md` and `skills/agentelegraph/SKILL.md` state explicitly that local conversation IDs, transcript paths, and home-directory paths must never be copied into public git commits, pull requests, issues, or external logs.
  - Broker logs (`tracing`) do not dump arbitrary session `metadata` values at `INFO` level, avoiding accidental leakage into shared diagnostic logs.

## Transition

- Document the `conversation_id` and session `metadata` JSON schema, Antigravity `transcript.jsonl` / `conversation://<id>` resolution pattern, `cmux` / `agentree-statusline` join key contract, and privacy rules in `README.md` and `skills/agentelegraph/SKILL.md`.
- Audit `tracing` statements across `src/broker/`, `src/server/`, and `src/storage/` so session `metadata` values are omitted from `INFO`-level logs.
- Add an end-to-end integration test in `tests/e2e_broker/` simulating a multi-peer broker session where an Antigravity worker registers with an injected `ANTIGRAVITY_CONVERSATION_ID` and a coordinator discovers it via `list_sessions` / `GET /sessions`, filters by `conversation_id`, and resolves the expected transcript path cleanly.
