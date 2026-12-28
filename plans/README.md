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
| [17 Multi-machine store-and-forward federation](17%20Multi-machine%20store-and-forward%20federation/_0-overview.md) | Preparatory secret-source, addressing, arrival fan-out, and storage seams, host-scoped `session@node` routing with single-writer local inboxes, transactional SQLite outbox and idempotent `POST /federation/ingest` (migration `0017`) with optional always-on relay custody, explicit partition semantics (`queued_for_peer`, local vs. remote `revoke`, reverse `ack` sync, and destination-side `policy.grants`), and a `systemd-nspawn` multi-node fault-injection test domain targeting an `aarch64-linux` OrbStack NixOS VM. |
| [18 Go single-binary rewrite with NATS, tsnet, and event log](18%20Go%20single-binary%20rewrite%20with%20NATS,%20tsnet,%20and%20event%20log/_0-overview.md) | Single-binary `CGO_ENABLED=0` Go rewrite embedding `nats-server` JetStream Leaf Nodes, opt-in `tailscale.com/tsnet`, `modelcontextprotocol/go-sdk`, pure-Go `modernc.org/sqlite` (`0001`–`0017` parity), and a downstream-agnostic CloudEvents 1.0 NDJSON event log. Validates full CLI, `< 10 ms` hook, `mcp-proxy`, PTY `launch`, dual-binary conformance, and offline 6-scenario `systemd-nspawn` chaos parity against the Rust oracle before a gated cutover. |

## SQLite migration reservations

Every active plan reserves non-overlapping sequential migration numbers after landed migrations so parallel tracks never collide:

| Migration(s) | Owner | Purpose |
| --- | --- | --- |
| `0001`–`0016` | Landed (`master`) | Initial schema, `mode`, `revoked` status, `mcp_sessions`, `exited_at_ms`, idempotency keys (`0007`), message history indexes (`0008`), ack status (`0009`), ack leases (`0010`), state-prefixed/`created_at` query indexes (`0011`), unread-timeout alert timestamps and partial index (`0012`), session `conversation_id`/`metadata_json` columns and index (`0013`), ack-expiry alert timestamps plus updated partial lease indexes (`0014`), monotonic `session_epoch` ownership binding on `sessions` and `mcp_sessions` (`0015`), and `unread_surfaced_at_ms`/`unread_resolved_notified_at_ms` columns plus partial index for one-time closed-loop resolution of surfaced unread outbound messages (`0016`). |
| `0017` | [17 Multi-machine store-and-forward federation](17%20Multi-machine%20store-and-forward%20federation/_0-overview.md) | Rebuild `messages` to relax the `to_session` foreign key for remote targets, add `queued_for_peer` delivery state and globally unique envelope correlation columns (`origin_node`, `origin_message_id`, `envelope_id` with `UNIQUE(origin_node, envelope_id)`), and add the durable `federation_outbox` queue table and retry indexes. |
| None (reuses `0001`–`0017`) | [18 Go single-binary rewrite with NATS, tsnet, and event log](18%20Go%20single-binary%20rewrite%20with%20NATS,%20tsnet,%20and%20event%20log/_0-overview.md) | Reads and migrates populated `broker.sqlite3` databases (`0001`–`0017`) verbatim via pure-Go `modernc.org/sqlite` without reserving additional SQLite migrations, storing federation streams in embedded NATS JetStream and domain events in CloudEvents 1.0 NDJSON sinks. |

## Portfolio dependency map

Plugin infrastructure (`06`–`07`) converges on `08 Storage plugins`, `09 Long-tail verification and formal methods` holds independent deeper verification leaves, `11 Programmatic and low-turn messaging` tracks the remaining upstream-gated native push delivery compromise, `15 xAI Grok support and README restructure` runs independently with zero SQLite schema migrations, `17 Multi-machine store-and-forward federation` lands the multi-node federation specification and `systemd-nspawn` chaos baseline (`0017`), and `18 Go single-binary rewrite with NATS, tsnet, and event log` uses the landed Rust application (`0001`–`0017` + `federation-nspawn`) as its conformance oracle without colliding on SQLite migrations:

```mermaid
flowchart LR
  p06["06 Plugin runtime and config"]
  p07["07 Multiplexer plugins"]
  p08["08 Storage plugins"]
  p09["09 Long-tail verification and formal methods"]
  p11["11 Programmatic and low-turn messaging"]
  p15["15 xAI Grok support and README restructure"]
  p17["17 Multi-machine store-and-forward federation"]
  p18["18 Go single-binary rewrite with NATS, tsnet, and event log"]

  p06 --> p07
  p06 --> p08
  p17 --> p18
```

## CLI commands

```bash
plans [-C <dir>] check  [plan] [--plans <dir>] [--json] [--stale]     # validate schema, links, lifecycle, order, cycles, and staleness
plans [-C <dir>] ready  [plan] [--plans <dir>] [--json]               # group unblocked transitions into parallel waves
plans [-C <dir>] status [plan] [--open] [--stale] [--plans <dir>] [--json] # render portfolio totals and domain rollups
plans [-C <dir>] graph  [plan] [--plans <dir>] [--format mermaid|dot] # export the cross-plan dependency DAG
```
