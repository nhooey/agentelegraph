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
| [18 Go single-binary rewrite with NATS, tsnet, and event log](18%20Go%20single-binary%20rewrite%20with%20NATS,%20tsnet,%20and%20event%20log/_0-overview.md) | Single-binary `CGO_ENABLED=0` Go rewrite embedding `nats-server` JetStream Leaf Nodes, opt-in `tailscale.com/tsnet`, `modelcontextprotocol/go-sdk`, pure-Go `modernc.org/sqlite` (`0001`–`0017` parity), and a downstream-agnostic CloudEvents 1.0 NDJSON event log. Validates full CLI, `< 10 ms` hook, `mcp-proxy`, PTY `launch`, dual-binary conformance, and offline 6-scenario `systemd-nspawn` chaos parity against the Rust oracle before a gated cutover. |
| [19 bbolt storage and tiered archive](19%20bbolt%20storage%20and%20tiered%20archive/_0-overview.md) | Embedded `go.etcd.io/bbolt` active store replacing Go's runtime `modernc.org/sqlite` backend behind `BrokerStore`, paired with a one-time `broker.sqlite3` (`0001`–`0017`) importer, a flexible retention and monthly archive engine, transparent merged read queries, and downstream-agnostic archive `status`/`run`/`export`/`purge` commands. |

## SQLite migration reservations

Every active plan reserves non-overlapping sequential migration numbers after landed migrations so parallel tracks never collide:

| Migration(s) | Owner | Purpose |
| --- | --- | --- |
| `0001`–`0017` | Landed (`master`) | Initial schema, `mode`, `revoked` status, `mcp_sessions`, `exited_at_ms`, idempotency keys (`0007`), message history indexes (`0008`), ack status (`0009`), ack leases (`0010`), state-prefixed/`created_at` query indexes (`0011`), unread-timeout alert timestamps and partial index (`0012`), session `conversation_id`/`metadata_json` columns and index (`0013`), ack-expiry alert timestamps plus updated partial lease indexes (`0014`), monotonic `session_epoch` ownership binding on `sessions` and `mcp_sessions` (`0015`), `unread_surfaced_at_ms`/`unread_resolved_notified_at_ms` columns plus partial index for one-time closed-loop resolution of surfaced unread outbound messages (`0016`), and `messages` FK relaxation, `queued_for_peer` delivery state, `(origin_node, envelope_id)` correlation/deduplication columns, and `federation_outbox` queue table with retry indexes (`0017`). |
| None (reuses `0001`–`0017`) | [18 Go single-binary rewrite with NATS, tsnet, and event log](18%20Go%20single-binary%20rewrite%20with%20NATS,%20tsnet,%20and%20event%20log/_0-overview.md) | Reads and migrates populated `broker.sqlite3` databases (`0001`–`0017`) verbatim via pure-Go `modernc.org/sqlite` without reserving additional SQLite migrations, storing federation streams in embedded NATS JetStream and domain events in CloudEvents 1.0 NDJSON sinks. |
| None (reads `0001`–`0017` on one-time import) | [19 bbolt storage and tiered archive](19%20bbolt%20storage%20and%20tiered%20archive/_0-overview.md) | Replaces Go's runtime SQLite store with embedded `go.etcd.io/bbolt` plus monthly compressed archive partitions while confining `modernc.org/sqlite` strictly to a one-time `broker.sqlite3` (`0001`–`0017`) importer. |

## Portfolio dependency map

Plugin infrastructure (`06`–`07`) converges on `08 Storage plugins`, `09 Long-tail verification and formal methods` holds independent deeper verification leaves, `11 Programmatic and low-turn messaging` tracks the remaining upstream-gated native push delivery compromise, `15 xAI Grok support and README restructure` runs independently with zero SQLite schema migrations, `18 Go single-binary rewrite with NATS, tsnet, and event log` uses the landed Rust application (`0001`–`0017` + `federation-nspawn`) as its conformance oracle without colliding on SQLite migrations, and `19 bbolt storage and tiered archive` builds on Plan `18`'s pure core and `BrokerStore` contract to replace Go's runtime SQLite store with `bbolt` plus tiered archiving:

```mermaid
flowchart LR
  p06["06 Plugin runtime and config"]
  p07["07 Multiplexer plugins"]
  p08["08 Storage plugins"]
  p09["09 Long-tail verification and formal methods"]
  p11["11 Programmatic and low-turn messaging"]
  p15["15 xAI Grok support and README restructure"]
  p18["18 Go single-binary rewrite with NATS, tsnet, and event log"]
  p19["19 bbolt storage and tiered archive"]

  p06 --> p07
  p06 --> p08
  p18 --> p19
```

## CLI commands

```bash
plans [-C <dir>] check  [plan] [--plans <dir>] [--json] [--stale]     # validate schema, links, lifecycle, order, cycles, and staleness
plans [-C <dir>] ready  [plan] [--plans <dir>] [--json]               # group unblocked transitions into parallel waves
plans [-C <dir>] status [plan] [--open] [--stale] [--plans <dir>] [--json] # render portfolio totals and domain rollups
plans [-C <dir>] graph  [plan] [--plans <dir>] [--format mermaid|dot] # export the cross-plan dependency DAG
```
