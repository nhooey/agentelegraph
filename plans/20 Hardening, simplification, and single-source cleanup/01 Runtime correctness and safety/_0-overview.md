---
state: implemented
needs:
  - core-broker-display-and-tailnet-hardening
  - federation-security-and-nats-outbox-reliability
  - archive-locking-crash-safety-and-tiered-query-hot-path
  - daemon-lifecycle-mcp-sessions-and-eventlog-resilience
---

# Runtime correctness and safety

Eliminates CPU hangs, cross-peer federation forgery, archive data-loss races, wake/session leaks, and daemon or EventLog shutdown deadlocks across the Go broker runtime.

## Desired state

- **Bounded core and transport execution:** Colored terminal wrapping advances past every non-CSI `\x1b` sequence, `resolveWaitTimeout` clamps against `int64` overflow, `core.CompileGlob` governs retention globs, `core.ParseClientVendor` matches `harness.Parse` aliases, MCP `query` exposes `include_archive`, and `tailnet/bridge` closes cleanly without `Accept` error busy-spins.
- **Fail-closed federation and reliable outbox delivery:** Federated delivery receipts and acks verify `env.OriginNode` against `existing.ToSession`'s remote node, failed publishes never strand idempotent retries, `FED_OUT` advisory acks never race `seqToOutbound`, `FED_RELAY` reclaims delivered envelopes, and remote consumer metrics reflect true connection state.
- **Crash-safe archive and hot-path queries:** Archive sweeps coordinate with `BrokerService` mutations, detect stale crash-torn manifests, write unique temp files, measure logical active payload bytes rather than freelist bloat, and skip archive decompression on pending-only hot paths without holding global write locks.
- **Leak-free daemon, MCP sessions, and EventLog sinks:** `RunDaemon` schedules periodic `PruneExpired`, shuts down `fedEngine` before `svc.Shutdown`, handles `serveErrCh` cleanly, evicts idle `McpSessionManager` entries without delete-vs-restore races or post-`CloseAll` timer leaks, and prevents `FanoutDispatcher` deadlocks or permanent `FileSink` rotation bricking.

### Check

- `go test -race ./internal/core/... ./internal/broker/... ./internal/protocol/... ./internal/tailnet/... ./internal/natsfed/... ./internal/storage/... ./internal/server/... ./internal/eventlog/...` passes all targeted regression, security, crash-recovery, and shutdown tests.
- Serialized MCP tool catalog stays flat Draft 2020-12 and within `<= 4,900 B` after adding `include_archive`.

## Scope boundaries

### Non-Goals

- CLI, `mcp-proxy`, hook, and setup bugs are owned by [02 CLI, config, proxy, and hooks fixes](<../02 CLI, config, proxy, and hooks fixes/_0-overview.md#desired-state>).
- Configuration schema and `uint64` config validation bounds are owned by [03 Config surface and Nix single-source collapse](<../03 Config surface and Nix single-source collapse/_0-overview.md#desired-state>).
- Dead-code deletion and storage codec deduplication are owned by [04 Go and OpenCode deep simplification](<../04 Go and OpenCode deep simplification/_0-overview.md#desired-state>).

## Leaves

- [01 Core broker display and tailnet hardening](<01 Core broker display and tailnet hardening.md>): non-CSI `\x1b` wrap hang, `WakeRunner` single-flight/timer/env-scrub, `resolveWaitTimeout` overflow, MCP `query` `include_archive`, vendor alias and glob parity, alert CloudEvents payload, and `tailnet/bridge` accept/close/splice unification.
- [02 Federation security and NATS outbox reliability](<02 Federation security and NATS outbox reliability.md>): cross-peer receipt/ack origin verification, outbox publish stranding, federation CloudEvents payload, `seqToOutbound` race, `FED_RELAY` reclamation, and consumer connected metrics.
- [03 Archive locking crash safety and tiered query hot path](<03 Archive locking crash safety and tiered query hot path.md>): sweeper TOCTOU protection, stale-manifest crash detection, unique temp files, logical active byte watermark, and pending-only lock-free `TieredStore` hot path.
- [04 Daemon lifecycle MCP sessions and EventLog resilience](<04 Daemon lifecycle MCP sessions and EventLog resilience.md>): `PruneExpired` scheduling, `McpSessionManager` eviction/races/header sync, `fedEngine` and `serveErrCh` shutdown ordering, `FanoutDispatcher` close deadlock, and `FileSink` rotation recovery.
