# Project plans

This directory holds version-controlled declarative plan graphs under `plans/<plan>/`, ordered with zero-padded prefixes in ideal implementation order.
Each plan organizes work by domain rather than by task kind, keeping observed reality, timeless desired invariants, and concrete transition steps inside each node.

## Active plans

| Plan | Ownership boundary |
| --- | --- |
| [04 Uniform query and outbound status](04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) | Uniform typed `Query` interface across CLI, HTTP (`POST /query`), MCP, and storage (`migrations/0011_query_indexes.sql`), compact six-tool MCP consolidation (`register`, `query`, `send`, `revoke`, `wait`, `ack` within `<= 4,500 B`), and piggybacked live caller awareness on every command. |
| [05 Unread timeout alerts](05%20Unread%20timeout%20alerts/_0-overview.md) | Delayed "not-read" notifications for pending peer messages (`migrations/0012_unread_timeout_alerts.sql`) built on the uniform `query` and MCP `send` surface (extending the `messages:` config section), with durable at-most-once alert scheduling, anti-loop safety invariants, and compact alert rendering. |
| [06 Plugin runtime and config](06%20Plugin%20runtime%20and%20config/_0-overview.md) | General stdio JSON-RPC 2.0 / NDJSON wire contract and supervision (`plugin-wire-runtime`, introduced alongside the first consumer in Plan `07`/`08`), layered `plugins:` YAML validation over `cli-plugin-config`, and base `services.agentelegraph.plugins` Nix module wiring. |
| [07 Multiplexer plugins](07%20Multiplexer%20plugins/_0-overview.md) | Bidirectional `multiplexer/*` capability contract (`detect`, `set_title`, optional `notify` and `status_badge`), bundled `cmux` and `tmux` plugins replacing hardcoded core/OpenCode invocations, `agentelegraph plugin verify` multiplexer conformance, and Nix module wiring. |
| [08 Storage plugins](08%20Storage%20plugins/_0-overview.md) | `storage/*` capability contract aligned with the complete `BrokerStore` surface (`mcp_sessions`, uniform `query`/`caller_awareness`, unread alerts, multi-bot reliability/observability, and Plan `10` metadata), async `StorageBackend` boundary with built-in SQLite, supervised `ExternalPluginStore`, storage conformance and differential property suite, Nix module wiring, and external plugin authoring guide. |
| [09 Long-tail verification and formal methods](09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md) | Independent pick-and-choose deep verification investments placed intentionally last: adding `crates/agentelegraph-core` to the existing Cargo workspace, embedded `stateright` protocol models, seeded virtual-clock Deterministic Simulation Testing (reusing `src/broker/clock.rs`), and targeted `cargo-mutants` in `devshells.analysis` plus fixture-based skill/hook evals. |
| [10 Peer conversation ID and transcript metadata](10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md) | Optional `conversation_id` and extensible session `metadata` (`migrations/0013_session_metadata.sql`) persisted on `register` and returned by `list_sessions` / `query`, automatic harness injection (`ANTIGRAVITY_CONVERSATION_ID`, Claude Code, OpenCode, Codex), coordinator transcript and `cmux` / `agentree-statusline` correlation without `--mode auto`, and local privacy guardrails aligned with `docs/networking.md`. |
| [11 Programmatic and low-turn messaging](11%20Programmatic%20and%20low-turn%20messaging/_0-overview.md) | Programmatic hook pre-registration, race-free reconnect proxying (`agentelegraph mcp-proxy`), single-call synchronous replies (`wait_reply_seconds`) and CLI fast paths, zero-echo programmatic rendering, multi-driver `PushChannelRegistry` with App sidecar bridge, and upstream-gated `antigravity-native-push-delivery`. |

## SQLite migration reservations

Every active plan reserves non-overlapping sequential migration numbers after landed migrations so parallel tracks never collide:

| Migration(s) | Owner | Purpose |
| --- | --- | --- |
| `0001`–`0010` | Landed (`master`) | Initial schema, `mode`, `revoked` status, `mcp_sessions`, `exited_at_ms`, idempotency keys (`0007`), message history indexes (`0008`), ack status (`0009`), and ack leases (`0010`). |
| `0011` | Landed (`master`; [04 Uniform query and outbound status](04%20Uniform%20query%20and%20outbound%20status/_0-overview.md)) | State-prefixed and `created_at` query indexes (`0011_query_indexes.sql`). |
| `0012` | [05 Unread timeout alerts](05%20Unread%20timeout%20alerts/_0-overview.md) | `unread_alert_at` and `unread_alert_sent_at` columns and partial index (`0012_unread_timeout_alerts.sql`). |
| `0013` | [10 Peer conversation ID and transcript metadata](10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md) | `conversation_id` and `metadata_json` session columns and index (`0013_session_metadata.sql`). |

## Portfolio dependency map

Core feature tracks (`04`–`05` and `06`–`07` in parallel) converge on `08 Storage plugins`, while `09 Long-tail verification and formal methods` holds independent deeper verification leaves, `10 Peer conversation ID and transcript metadata` adds an independent session-identity metadata track aligned with `04` and `08`, and `11 Programmatic and low-turn messaging` tracks low-turn messaging and upstream-gated native push delivery alongside `04` and `10`:

```mermaid
flowchart LR
  p04["04 Uniform query and outbound status"]
  p05["05 Unread timeout alerts"]
  p06["06 Plugin runtime and config"]
  p07["07 Multiplexer plugins"]
  p08["08 Storage plugins"]
  p09["09 Long-tail verification and formal methods"]
  p10["10 Peer conversation ID and transcript metadata"]
  p11["11 Programmatic and low-turn messaging"]

  p04 --> p05
  p04 --> p08
  p05 --> p08
  p06 --> p07
  p06 --> p08
  p04 --> p09
  p05 --> p09
  p10 -.->|"aligns with"| p04
  p10 -.->|"carries into"| p08
  p11 -.->|"aligns with"| p04
  p11 -.->|"uses metadata from"| p10
```

## CLI commands

```bash
plans [-C <dir>] check  [plan] [--plans <dir>] [--json] [--stale]     # validate schema, links, lifecycle, order, cycles, and staleness
plans [-C <dir>] ready  [plan] [--plans <dir>] [--json]               # group unblocked transitions into parallel waves
plans [-C <dir>] status [plan] [--open] [--stale] [--plans <dir>] [--json] # render portfolio totals and domain rollups
plans [-C <dir>] graph  [plan] [--plans <dir>] [--format mermaid|dot] # export the cross-plan dependency DAG
```
