# Project plans

This directory holds version-controlled declarative plan graphs under `plans/<plan>/`, ordered with zero-padded prefixes in ideal implementation order.
Each plan organizes work by domain rather than by task kind, keeping observed reality, timeless desired invariants, and concrete transition steps inside each node.

## Active plans

| Plan | Ownership boundary |
| --- | --- |
| [02 DRY and crate adoption](02%20DRY%20and%20crate%20adoption/_0-overview.md) | Preparatory cleanup (4 of 13 leaves already implemented: shared `McpHttpClient`, `/healthz` unification, SQLite row decoding, `chrono` UTC) adopting `tempfile`, `which`, `shlex`, `wildmatch`, `anstyle-parse`, `etcetera`, `humantime`, `textwrap`, and `comfy-table`, deduplicating hooks and `src/bin/` helpers, introducing explicit state machines, typed domain wrappers, and an internal `HarnessAdapter` trait, and finishing remaining module splits (`src/server/http.rs`, `src/hooks/antigravity/`). |
| [03 Deterministic guardrails](03%20Deterministic%20guardrails/_0-overview.md) | Fast, high-ROI guardrails and test-suite speedups complementing the already-wired `cargo-nextest` and `devshells.analysis`: `clippy.toml` disallowed APIs, `cargo-machete` and `cargo-deny` checks in `dev/checks/`, `proptest` differential `InMemoryStore`/`SqliteStore` parity and chunk-boundary fuzzing, `insta` golden snapshots, single-binary integration consolidation, `tokio::time::pause()` virtual time, and in-memory SQLite tests. |
| [04 Uniform query and outbound status](04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) | Uniform typed `Query` interface across CLI, HTTP (`POST /query`), MCP, and storage (`migrations/0011_query_indexes.sql`), compact six-tool MCP consolidation (`register`, `query`, `send`, `revoke`, `wait`, `ack` within `<= 4,500 B`), and piggybacked live caller awareness on every command. |
| [05 Unread timeout alerts](05%20Unread%20timeout%20alerts/_0-overview.md) | Delayed "not-read" notifications for pending peer messages (`migrations/0012_unread_timeout_alerts.sql`) built on the uniform `query` and MCP `send` surface (sharing the `messages:` config section with Plan `12`), with durable at-most-once alert scheduling, anti-loop safety invariants, and compact alert rendering. |
| [06 Plugin runtime and config](06%20Plugin%20runtime%20and%20config/_0-overview.md) | Plugin config definitions (`implemented`) plus deferred general stdio JSON-RPC 2.0 / NDJSON wire contract and supervision (`plugin-wire-runtime`, introduced alongside the first consumer in Plan `07`/`08`), layered `plugins:` YAML validation over `cli-plugin-config`, and base `services.agentelegraph.plugins` Nix module wiring. |
| [07 Multiplexer plugins](07%20Multiplexer%20plugins/_0-overview.md) | Bidirectional `multiplexer/*` capability contract (`detect`, `set_title`, optional `notify` and `status_badge`), bundled `cmux` and `tmux` plugins replacing hardcoded core/OpenCode invocations, `agentelegraph plugin verify` multiplexer conformance, and Nix module wiring. |
| [08 Storage plugins](08%20Storage%20plugins/_0-overview.md) | `storage/*` capability contract aligned with the complete `BrokerStore` surface (`mcp_sessions`, uniform `query`/`caller_awareness`, unread alerts, and Plan `10`/`12` operations), async `StorageBackend` boundary with built-in SQLite, supervised `ExternalPluginStore`, storage conformance and differential property suite, Nix module wiring, and external plugin authoring guide. |
| [09 Long-tail verification and formal methods](09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md) | Independent pick-and-choose deep verification investments placed intentionally last: adding `crates/agentelegraph-core` to the existing Cargo workspace, embedded `stateright` protocol models, seeded virtual-clock Deterministic Simulation Testing (reusing Plan `12`'s `Clock` seam), and targeted `cargo-mutants` in `devshells.analysis` plus fixture-based skill/hook evals. |
| [10 Peer conversation ID and transcript metadata](10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md) | Optional `conversation_id` and extensible session `metadata` (`migrations/0013_session_metadata.sql`) persisted on `register` and returned by `list_sessions` / `query`, automatic harness injection (`ANTIGRAVITY_CONVERSATION_ID`, Claude Code, OpenCode, Codex), coordinator transcript and `cmux` / `agentree-statusline` correlation without `--mode auto`, and local privacy guardrails aligned with `docs/networking.md`. |
| [11 Programmatic and low-turn messaging](11%20Programmatic%20and%20low-turn%20messaging/_0-overview.md) | Twelve of thirteen workstreams implemented on `master` (HTTP pre-registration, `"overwrite"` fix, `BindBarrier`, `agentelegraph mcp-proxy`, `wait_reply_seconds` + CLI fast paths, zero-echo programmatic display, `PushChannelRegistry` + App sidecar, and `agy` canaries), leaving only upstream-gated `antigravity-native-push-delivery`. |
| [12 Multi-bot reliability and observability](12%20Multi-bot%20reliability%20and%20observability/_0-overview.md) | Injectable broker `Clock`, `BrokerOptions`, and shared `InMemoryStore`/`SqliteStore` contract harness (`broker-prefactoring`), sender-provided `idempotency_key` deduplication (`0007`), permanent static bot identities (`sessions.identities` via `secret_env`/`secret_file`) with cross-vendor takeover and authenticated read-only conversation history (`0008`, `GET /messages`, `agentelegraph messages`), explicit recipient acknowledgment and progress states (`accepted`, `started`, `finished`, `failed`) with opt-in ack lease expiry (`0009`–`0010`), declarative peer-to-peer ACLs and broadcast policy (`policy.rules`), metadata-only live conversation and wait-time observability (`GET /activity`, `agentelegraph activity`), concise high-level multi-machine networking guide linking official Tailscale and WireGuard docs by exact page title, and full end-to-end integration tests across all five workflows. |

## SQLite migration reservations

Every active plan reserves non-overlapping sequential migration numbers after `0006_session_exited_at.sql` so parallel tracks never collide:

| Migration(s) | Owner | Purpose |
| --- | --- | --- |
| `0001`–`0006` | Landed (`master`) | Initial schema, `mode`, `revoked` status, `mcp_sessions`, `exited_at_ms`. |
| `0007`–`0010` | [12 Multi-bot reliability and observability](12%20Multi-bot%20reliability%20and%20observability/_0-overview.md) | Idempotency keys (`0007`), message history indexes (`0008`), ack status (`0009`), ack leases (`0010`). |
| `0011` | [04 Uniform query and outbound status](04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) | `created_at` query index (`0011_query_indexes.sql`). |
| `0012` | [05 Unread timeout alerts](05%20Unread%20timeout%20alerts/_0-overview.md) | `unread_alert_at` and `unread_alert_sent_at` columns and partial index (`0012_unread_timeout_alerts.sql`). |
| `0013` | [10 Peer conversation ID and transcript metadata](10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md) | `conversation_id` and `metadata_json` session columns and index (`0013_session_metadata.sql`). |

## Portfolio dependency map

`02 DRY and crate adoption` and `03 Deterministic guardrails` establish clean shared seams and fast automated checks ahead of core feature tracks (`04`–`05` and `06`–`07` in parallel, converging on `08 Storage plugins`), while `09 Long-tail verification and formal methods` holds independent deeper verification leaves, `10 Peer conversation ID and transcript metadata` adds an independent session-identity metadata track aligned with `04` and `08`, and `11 Programmatic and low-turn messaging` layers low-turn hook registration, reconnect proxying, synchronous request/reply, zero-echo rendering, and push-delivery tracks alongside `04` and `10`:

```mermaid
flowchart LR
  p02["02 DRY and crate adoption"]
  p03["03 Deterministic guardrails"]
  p04["04 Uniform query and outbound status"]
  p05["05 Unread timeout alerts"]
  p06["06 Plugin runtime and config"]
  p07["07 Multiplexer plugins"]
  p08["08 Storage plugins"]
  p09["09 Long-tail verification and formal methods"]
  p10["10 Peer conversation ID and transcript metadata"]
  p11["11 Programmatic and low-turn messaging"]
  p12["12 Multi-bot reliability and observability"]

  p02 --> p03
  p03 -.->|"recommended first"| p04
  p04 --> p05
  p04 --> p08
  p05 --> p08
  p06 --> p07
  p06 --> p08
  p03 --> p09
  p04 --> p09
  p05 --> p09
  p10 -.->|"aligns with"| p04
  p10 -.->|"carries into"| p08
  p11 -.->|"aligns with"| p04
  p11 -.->|"uses metadata from"| p10
  p12 -.->|"aligns with"| p04
  p12 -.->|"shares messages: config"| p05
  p12 -.->|"carries into"| p08
  p12 -.->|"shares Clock"| p09
```

## CLI commands

```bash
plans [-C <dir>] check  [plan] [--plans <dir>] [--json] [--stale]     # validate schema, links, lifecycle, order, cycles, and staleness
plans [-C <dir>] ready  [plan] [--plans <dir>] [--json]               # group unblocked transitions into parallel waves
plans [-C <dir>] status [plan] [--open] [--stale] [--plans <dir>] [--json] # render portfolio totals and domain rollups
plans [-C <dir>] graph  [plan] [--plans <dir>] [--format mermaid|dot] # export the cross-plan dependency DAG
```
