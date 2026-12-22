# Project plans

This directory holds version-controlled declarative plan graphs under `plans/<plan>/`, ordered with zero-padded prefixes in ideal implementation order.
Each plan organizes work by domain rather than by task kind, keeping observed reality, timeless desired invariants, and concrete transition steps inside each node.

## Active plans

| Plan | Ownership boundary |
| --- | --- |
| [06 Plugin runtime and config](06%20Plugin%20runtime%20and%20config/_0-overview.md) | General stdio JSON-RPC 2.0 / NDJSON wire contract and supervision (`plugin-wire-runtime`, introduced alongside the first consumer in Plan `07`/`08`), layered `plugins:` YAML validation over `cli-plugin-config`, and base `services.agentelegraph.plugins` Nix module wiring. |
| [07 Multiplexer plugins](07%20Multiplexer%20plugins/_0-overview.md) | Bidirectional `multiplexer/*` capability contract (`detect`, `set_title`, optional `notify` and `status_badge`), bundled `cmux` and `tmux` plugins replacing hardcoded core/OpenCode invocations, `agentelegraph plugin verify` multiplexer conformance, and Nix module wiring. |
| [08 Storage plugins](08%20Storage%20plugins/_0-overview.md) | `storage/*` capability contract aligned with the complete `BrokerStore` surface (`mcp_sessions`, uniform `query`/`caller_awareness`, unread alerts, session `conversation_id`/`metadata`, and multi-bot reliability/observability), async `StorageBackend` boundary with built-in SQLite, supervised `ExternalPluginStore`, storage conformance and differential property suite, Nix module wiring, and external plugin authoring guide. |
| [09 Long-tail verification and formal methods](09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md) | Independent pick-and-choose deep verification investments placed intentionally last: adding `crates/agentelegraph-core` to the existing Cargo workspace, embedded `stateright` protocol models, seeded virtual-clock Deterministic Simulation Testing (reusing `src/broker/clock.rs`), and targeted `cargo-mutants` in `devshells.analysis` plus fixture-based skill/hook evals. |
| [11 Programmatic and low-turn messaging](11%20Programmatic%20and%20low-turn%20messaging/_0-overview.md) | Programmatic hook pre-registration, race-free reconnect proxying (`agentelegraph mcp-proxy`), single-call synchronous replies (`wait_reply_seconds`) and CLI fast paths, zero-echo programmatic rendering, multi-driver `PushChannelRegistry` with App sidecar bridge, and upstream-gated `antigravity-native-push-delivery`. |
| [13 Security and reliability hardening](13%20Security%20and%20reliability%20hardening/_0-overview.md) | `v0.2.1` security and correctness critical path: shared Axum `Host`/`Origin`/JSON middleware, `tower-http` body-limit layer, and Tailscale `/mcp` `allowed_hosts`, authenticated `POST /waiters/cancel`, monotonic `session_epoch` (`0015`), alert/channel spoofing defense and query redaction, atomic alert/broadcast batches and WAL permissions, unified `std::fs::File::lock`-locked credential store and 6-tool `PreToolUse` patcher, `mcp-proxy` and stream-drop lifecycle safety, OpenCode `never`/parity fixes, `push-bridge` durable outbox, PTY `SIGTERM` deadlock fix, CLI `send` fixes, and `since_id` pagination. |
| [14 Storage CLI packaging and verification](14%20Storage%20CLI%20packaging%20and%20verification/_0-overview.md) | Post-`v0.2.1` structural consolidation and parity: single SQLite message row decoder, query-plan/age/migration hardening, pure `BrokerState::query` retiring legacy shims under `store_differential` fuzzing, unified CLI response shell and MCP/HTTP/display parity, async pane-targeted mux titles and bounded transcript reads, typed Nix module options (including `plugins` and `sessions.identities` `wake_command`) with `serve.rs`/`setup`/`flake.nix` parity, shared integration test harness with sleep removal, live-broker CLI and alert E2E suites, and doc/schema/canary parity. |

## SQLite migration reservations

Every active plan reserves non-overlapping sequential migration numbers after landed migrations so parallel tracks never collide:

| Migration(s) | Owner | Purpose |
| --- | --- | --- |
| `0001`–`0014` | Landed (`master`) | Initial schema, `mode`, `revoked` status, `mcp_sessions`, `exited_at_ms`, idempotency keys (`0007`), message history indexes (`0008`), ack status (`0009`), ack leases (`0010`), state-prefixed/`created_at` query indexes (`0011`), unread-timeout alert timestamps and partial index (`0012`), session `conversation_id`/`metadata_json` columns and index (`0013`), and ack-expiry alert timestamps plus updated partial lease indexes (`0014`). |
| `0015` | [13 Security and reliability hardening](13%20Security%20and%20reliability%20hardening/_0-overview.md) | Monotonic `session_epoch` column on `sessions` and `mcp_sessions` preventing stale `bound_session` ownership bypasses across reclamation and takeover. |

## Portfolio dependency map

Security and reliability hardening (`13`) unblocks the `v0.2.1` release and feeds into post-`v0.2.1` storage, CLI, packaging, and verification consolidation (`14`), while plugin infrastructure (`06`–`07`) converges on `08 Storage plugins`, `09 Long-tail verification and formal methods` holds independent deeper verification leaves, and `11 Programmatic and low-turn messaging` tracks the remaining upstream-gated native push delivery compromise:

```mermaid
flowchart LR
  p13["13 Security and reliability hardening"]
  p14["14 Storage CLI packaging and verification"]
  p06["06 Plugin runtime and config"]
  p07["07 Multiplexer plugins"]
  p08["08 Storage plugins"]
  p09["09 Long-tail verification and formal methods"]
  p11["11 Programmatic and low-turn messaging"]

  p13 --> p14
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
