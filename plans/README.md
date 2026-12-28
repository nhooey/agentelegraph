# Project plans

This directory holds version-controlled declarative plan graphs under `plans/<plan>/`, ordered with zero-padded prefixes in ideal implementation order.
Each plan organizes work by domain rather than by task kind, keeping observed reality, timeless desired invariants, and concrete transition steps inside each node.

## Active plans

| Plan | Ownership boundary |
| --- | --- |
| [06 Plugin runtime and config](06%20Plugin%20runtime%20and%20config/_0-overview.md) | General stdio JSON-RPC 2.0 / NDJSON wire contract and supervision (`plugin-wire-runtime`, introduced alongside the first consumer in Plan `07`/`08`), layered `plugins:` YAML validation over `cli-plugin-config`, and base `services.agentelegraph.plugins` Nix module wiring. |
| [07 Multiplexer plugins](07%20Multiplexer%20plugins/_0-overview.md) | Bidirectional `multiplexer/*` capability contract (`detect`, `set_title`, optional `notify` and `status_badge`), bundled `tmux` plugin replacing hardcoded core/OpenCode invocations, `agentelegraph plugin verify` multiplexer conformance, and Nix module wiring. |
| [08 Storage plugins](08%20Storage%20plugins/_0-overview.md) | `storage/*` capability contract aligned with the complete `BrokerStore` surface (`mcp_sessions`, uniform `query`/`caller_awareness`, unread alerts, session `conversation_id`/`metadata`, and multi-bot reliability/observability), async `StorageBackend` boundary with built-in SQLite, supervised `ExternalPluginStore`, storage conformance and differential property suite, Nix module wiring, and external plugin authoring guide. |
| [09 Long-tail verification and formal methods](09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md) | Independent pick-and-choose deep verification investments placed intentionally last: adding `crates/agentelegraph-core` to the existing Cargo workspace, embedded `stateright` protocol models, seeded virtual-clock Deterministic Simulation Testing (reusing `src/broker/clock.rs`), and targeted `cargo-mutants` in `devshells.analysis` plus fixture-based skill/hook evals. |
| [11 Programmatic and low-turn messaging](11%20Programmatic%20and%20low-turn%20messaging/_0-overview.md) | Programmatic hook pre-registration, race-free reconnect proxying (`agentelegraph mcp-proxy`), single-call synchronous replies (`wait_reply_seconds`) and CLI fast paths, zero-echo programmatic rendering, multi-driver `PushChannelRegistry` with App sidecar bridge, and upstream-gated `antigravity-native-push-delivery`. |
| [15 xAI Grok support and README restructure](15%20xAI%20Grok%20support%20and%20README%20restructure/_0-overview.md) | Preparatory setup, launch, credential, and lifecycle-hook refactorings, Day-1 xAI Grok Build CLI (`grok`) and Agents Window desktop support, a restructured `README.md` and vendor-grouped CLI/Desktop capabilities matrix with explicit networking and wakeup boundaries, and smoke-gated Phase 2 Grok lifecycle hooks, Nix permissions, and E2E coverage. |
| [16 Unread awareness resolution and plugin hygiene](16%20Unread%20awareness%20resolution%20and%20plugin%20hygiene/_0-overview.md) | In-broker `send` handoff for active `wait` listeners, raising default `display.outbound_unread_min_age_seconds` (`0 → 30`) while keeping agent JSON awareness immediate, one-time closed-loop resolution lines (`✅ Read` / `↩️ Revoked`) for surfaced unread outbound messages (migration `0016`), and Antigravity `hooks.json` top-level named-group compliance with `agy plugin validate --strict`. |
| [17 Multi-machine store-and-forward federation](17%20Multi-machine%20store-and-forward%20federation/_0-overview.md) | Preparatory secret-source, addressing, arrival fan-out, and storage seams, host-scoped `session@node` routing with single-writer local inboxes, transactional SQLite outbox and idempotent `POST /federation/ingest` (migration `0017`) with optional always-on relay custody, explicit partition semantics (`queued_for_peer`, local vs. remote `revoke`, reverse `ack` sync, and destination-side `policy.grants`), and a `systemd-nspawn` multi-node fault-injection test domain targeting an `aarch64-linux` OrbStack NixOS VM. |

## SQLite migration reservations

Every active plan reserves non-overlapping sequential migration numbers after landed migrations so parallel tracks never collide:

| Migration(s) | Owner | Purpose |
| --- | --- | --- |
| `0001`–`0015` | Landed (`master`) | Initial schema, `mode`, `revoked` status, `mcp_sessions`, `exited_at_ms`, idempotency keys (`0007`), message history indexes (`0008`), ack status (`0009`), ack leases (`0010`), state-prefixed/`created_at` query indexes (`0011`), unread-timeout alert timestamps and partial index (`0012`), session `conversation_id`/`metadata_json` columns and index (`0013`), ack-expiry alert timestamps plus updated partial lease indexes (`0014`), and monotonic `session_epoch` ownership binding on `sessions` and `mcp_sessions` (`0015`). |
| `0016` | [16 Unread awareness resolution and plugin hygiene](16%20Unread%20awareness%20resolution%20and%20plugin%20hygiene/_0-overview.md) | Persist `unread_surfaced_at` and `unread_resolved_notified_at` columns plus a partial index for one-time closed-loop resolution of surfaced unread outbound messages. |
| `0017` | [17 Multi-machine store-and-forward federation](17%20Multi-machine%20store-and-forward%20federation/_0-overview.md) | Rebuild `messages` to relax the `to_session` foreign key for remote targets, add `queued_for_peer` delivery state and globally unique envelope correlation columns (`origin_node`, `origin_message_id`, `envelope_id` with `UNIQUE(origin_node, envelope_id)`), and add the durable `federation_outbox` queue table and retry indexes. |

## Portfolio dependency map

Plugin infrastructure (`06`–`07`) converges on `08 Storage plugins`, `09 Long-tail verification and formal methods` holds independent deeper verification leaves, `11 Programmatic and low-turn messaging` tracks the remaining upstream-gated native push delivery compromise, `15 xAI Grok support and README restructure` runs independently with zero SQLite schema migrations, `16 Unread awareness resolution and plugin hygiene` runs independently (reserving migration `0016`), and `17 Multi-machine store-and-forward federation` runs independently while sequencing its `messages` rebuild migration (`0017`) cleanly after `0016`:

```mermaid
flowchart LR
  p06["06 Plugin runtime and config"]
  p07["07 Multiplexer plugins"]
  p08["08 Storage plugins"]
  p09["09 Long-tail verification and formal methods"]
  p11["11 Programmatic and low-turn messaging"]
  p15["15 xAI Grok support and README restructure"]
  p16["16 Unread awareness resolution and plugin hygiene"]
  p17["17 Multi-machine store-and-forward federation"]

  p06 --> p07
  p06 --> p08
```

## CLI commands

```bash
plans [-C <dir>] check  [plan] [--plans <dir>] [--json] [--stale]     # validate schema, links, lifecycle, order, cycles, and staleness
plans [-C <dir>] ready  [plan] [--plans <dir>] [--json]               # group unblocked transitions into parallel waves
plans [-C <dir>] status [plan] [--open] [--stale] [--plans <dir>] [--json] # render portfolio totals and domain rollups
plans [-C <dir>] graph  [plan] [--plans <dir>] [--format mermaid|dot] # export the cross-plan dependency DAG
```
