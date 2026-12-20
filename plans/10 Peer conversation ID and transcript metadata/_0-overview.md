---
state: proposed
needs:
  - session-metadata-schema-and-store
  - register-and-discovery-api
  - auto-inject-conversation-id
  - transcript-and-statusline-correlation
observed-commit: 9c9f6b6
---

# Peer conversation ID and transcript metadata

## Observed state

Registered peer sessions in `src/core/model/session.rs` (`SessionRecord`, `PeerSummary`, and `RegisterInput`) and the SQLite `sessions` table (`migrations/0001_initial.sql` through `migrations/0006_session_exited_at.sql`) store `session_id`, `vendor`, `workspace`, `description`, `supports_claude_channel`, `mode`, timestamps, and `exited_at_ms`, with no `conversation_id` column or extensible session `metadata` map.
Harness hooks and plugins already know the local harness conversation identifier—`src/hooks/antigravity/pre_register.rs` reads `conversationId` and `ANTIGRAVITY_CONVERSATION_ID`, `src/hooks/claude/pre_register.rs` reads `session_id` and `transcript_path`, `plugins/opencode/agentelegraph.ts` receives `sessionID`, and `src/hooks/codex.rs` inspects Codex rollout files—yet none of those identifiers are sent on `register` or returned by `list_sessions`.
Because peers do not advertise their local conversation IDs through the broker, parent coordinators and status tools (`cmux` pane lists and `agentree-statusline`) cannot deterministically map an `agentelegraph` peer back to its harness transcript (such as Antigravity's `~/.gemini/antigravity-cli/brain/<conversation-id>/.system_generated/logs/transcript.jsonl`), render clickable `conversation://<id>` links, or inspect worker progress without resorting to broad cross-repo write access (`--mode auto`) or brittle heuristics.

## Non-goals

- Replacing `list_sessions` with the unified `query` tool and `CommandEnvelope<T>` belongs to [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md); this plan works cleanly on the current `register` / `list_sessions` surface and defines fields that carry straight into `04`'s `SessionQueryRow` and `SessionSelector` once consolidated.
- External storage plugin supervision and `storage/*` wire framing belong to [Storage plugins](../08%20Storage%20plugins/_0-overview.md); this plan keeps `conversation_id` and `metadata` as plain serializable primitives on `SessionRecord` and `PeerSummary` so `08`'s `storage/*` DTOs inherit them with zero impedance mismatch.
- Streaming transcript contents through `agentelegraph` messages or indexing full transcript bodies inside SQLite is out of scope; the broker shares only compact local identifiers and bounded string metadata so local coordinators can open transcripts directly on disk.
- Exposing broker session metadata publicly beyond `127.0.0.1` (or a private Tailscale/WireGuard VPN explicitly configured per `docs/networking.md`) or propagating conversation IDs into git commits, pull requests, or remote services is strictly out of scope.

## Rabbit holes

> [!WARNING]
> Do not allow session `metadata` or `conversation_id` schema additions to push the flat Draft 2020-12 MCP tool catalog past its compact byte budget (`<= 4,500 B` across the consolidated six-tool catalog and session metadata additions), or Antigravity CLI's 20k-token customization budget will silently evict `agentelegraph` tools.

- Do not store unbounded blobs, raw transcript text, or secret tokens in session `metadata`; enforce strict key/value count and byte-length caps in `src/core/model/session.rs` so `list_sessions` and `register`'s `active_peers` stay fast and compact.
- Do not fail `register` when a harness does not expose a conversation ID (for example, standalone CLI calls, custom vendors, or environments where `ANTIGRAVITY_CONVERSATION_ID` is unset); `conversation_id` and `metadata` must always remain optional and preserve existing values on secret-authenticated reconnects when omitted.
- Do not hardcode OS-specific user home paths in tracked code, tests, or docs; resolve Antigravity and peer transcript locations relative to the caller's configured home or XDG directories.

## Architecture and domain split

- **Storage:** extend `SessionRecord`, `PeerSummary`, `RegisterInput`, and `SessionFilter` with optional `conversation_id` and bounded `metadata: BTreeMap<String, String>`, add SQLite migration `migrations/0013_session_metadata.sql` (strictly after landed `0007`–`0011` and Plan `05`'s `0012`) adding `conversation_id` (indexed) and `metadata_json` to `sessions`, and keep `SqliteStore` and `InMemoryStore` in parity.
- **Protocol:** expose optional `conversation_id` and `metadata` on MCP `register`, return them on `register` (`session` and `active_peers`) and `list_sessions` (with optional `conversation_id` filter predicate), mirror them across HTTP (`POST /sessions/register`, `GET /sessions`), `BrokerService`, `BrokerClient`, and CLI `agentelegraph sessions` (`--json` and table output).
- **Harnesses:** automatically inject `ANTIGRAVITY_CONVERSATION_ID` (and peer harness conversation/transcript IDs for Claude Code, OpenCode, and Codex) during `register` via `PreToolUse` hooks, the OpenCode plugin, `agentelegraph launch`, and `skills/agentelegraph/SKILL.md`.
- **Coordinator:** define the coordinator and status-line consumption contract for resolving Antigravity `transcript.jsonl` paths, rendering clickable `conversation://<id>` links, correlating `cmux` panes and `agentree-statusline` rows without `--mode auto`, and enforcing local loopback-only privacy guardrails.

```mermaid
flowchart LR
  storage["Storage (session metadata schema and store)"]
  protocol["Protocol (register, list_sessions, HTTP, CLI)"]
  harnesses["Harnesses (Antigravity, Claude, OpenCode, Codex)"]
  coordinator["Coordinator (transcript, statusline, privacy)"]

  storage --> protocol
  protocol --> harnesses
  protocol --> coordinator
  harnesses --> coordinator
```

## Desired state

- `register` accepts optional `conversation_id` and extensible string `metadata`, persists them on the session record in SQLite and `InMemoryStore`, and returns them on `register`, `list_sessions` (and `04`'s `query` sessions view once consolidated), HTTP `GET /sessions`, and `agentelegraph sessions --json`.
- `list_sessions` (and `send_message` `to_filter`) supports optional `conversation_id` filtering alongside existing session facets while keeping the MCP tool catalog flat Draft 2020-12 and within its serialized byte cap.
- Antigravity, Claude Code, OpenCode, and Codex automatically supply their native conversation/session IDs (and optional local transcript metadata when available) on `register` without manual prompt entry, while gracefully omitting them when unavailable.
- Parent coordinators and status tools (`cmux` and `agentree-statusline`) can map any `agentelegraph` peer to its local `conversation_id`, read Antigravity's `~/.gemini/antigravity-cli/brain/<conversation-id>/.system_generated/logs/transcript.jsonl` directly, and render `conversation://<id>` links without requiring `--mode auto`.
- Conversation IDs and session metadata remain strictly inside the local user-owned SQLite database and loopback broker (`127.0.0.1` by default, or private Tailscale/WireGuard VPN when explicitly configured via `docs/networking.md`), with validation rejecting oversized or control-character payloads and documentation/tests ensuring they never leak into public commits or pull requests.

### Check

- `cargo test` passes unit, SQLite migration, `InMemoryStore`/`SqliteStore` parity, MCP schema compactness, HTTP/CLI round-trip, harness hook injection, and coordinator correlation tests.
- `nix fmt` produces no diffs and `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Nix module evaluation checks.
