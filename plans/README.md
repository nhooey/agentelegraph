# Project plans

This directory holds version-controlled declarative plan graphs under `plans/<plan>/`, ordered with zero-padded prefixes in ideal implementation order.
Each plan organizes work by domain rather than by task kind, keeping observed reality, timeless desired invariants, and concrete transition steps inside each node.

## Active plans

| Plan | Ownership boundary |
| --- | --- |
| [01 DRY and crate adoption](01%20DRY%20and%20crate%20adoption/_0-overview.md) | Preparatory cleanup adopting `tempfile`, `which`, `chrono`, `shlex`, `wildmatch`, `anstyle-parse`, `etcetera`, `humantime`, `textwrap`, and `comfy-table`, unifying `/healthz` into `BrokerClient`, extracting `McpHttpClient`, and deduplicating hooks, SQLite row decoding, and `src/bin/` helpers. |
| [02 Deterministic guardrails](02%20Deterministic%20guardrails/_0-overview.md) | Fast, high-ROI guardrails protecting downstream plans: `clippy.toml` disallowed APIs, `cargo-machete` and `cargo-deny` Nix checks, `proptest` differential `InMemoryStore`/`SqliteStore` parity and chunk-boundary fuzzing, `insta` golden snapshots, and `cargo-nextest`. |
| [03 Uniform query and outbound status](03%20Uniform%20query%20and%20outbound%20status/_0-overview.md) | Uniform typed `Query` interface across CLI, HTTP, MCP, and storage, five-tool MCP consolidation (`register`, `query`, `send`, `revoke`, `wait`), and piggybacked live caller awareness on every command. |
| [04 Unread timeout alerts](04%20Unread%20timeout%20alerts/_0-overview.md) | Delayed "not-read" notifications for pending peer messages built on the uniform `query` and five-tool MCP `send` surface, with durable at-most-once alert scheduling, anti-loop safety invariants, and compact alert rendering. |
| [05 Plugin runtime and config](05%20Plugin%20runtime%20and%20config/_0-overview.md) | General stdio JSON-RPC 2.0 / NDJSON wire contract, long-lived supervised and one-shot execution modes, structured error taxonomy, unified `plugins:` YAML configuration with layered merging, and base `services.agentelegraph.plugins` Nix module wiring. |
| [06 Multiplexer plugins](06%20Multiplexer%20plugins/_0-overview.md) | Bidirectional `multiplexer/*` capability contract (`detect`, `set_title`, optional `notify` and `status_badge`), bundled `cmux` and `tmux` plugins replacing hardcoded core/OpenCode invocations, `agentelegraph plugin verify` multiplexer conformance, and Nix module wiring. |
| [07 Storage plugins](07%20Storage%20plugins/_0-overview.md) | `storage/*` capability contract aligned with the final `BrokerStore` surface (`mcp_sessions`, uniform `query`/`caller_awareness`, and unread-alert state), async `StorageBackend` boundary with built-in SQLite, supervised `ExternalPluginStore`, storage conformance and differential property suite, Nix module wiring, and external plugin authoring guide. |
| [08 Long-tail verification and formal methods](08%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md) | Independent pick-and-choose deep verification investments placed intentionally last: `crates/agentelegraph-core` workspace boundary, embedded `stateright` protocol models, seeded virtual-clock Deterministic Simulation Testing (DST), and targeted `cargo-mutants` plus fixture-based skill/hook evals. |

## Portfolio dependency map

`01 DRY and crate adoption` and `02 Deterministic guardrails` establish clean shared seams and fast automated checks ahead of core feature tracks (`03`–`04` and `05`–`06` in parallel, converging on `07 Storage plugins`), while `08 Long-tail verification and formal methods` holds independent deeper verification leaves that do not block product delivery:

```mermaid
flowchart LR
  p01["01 DRY and crate adoption"]
  p02["02 Deterministic guardrails"]
  p03["03 Uniform query and outbound status"]
  p04["04 Unread timeout alerts"]
  p05["05 Plugin runtime and config"]
  p06["06 Multiplexer plugins"]
  p07["07 Storage plugins"]
  p08["08 Long-tail verification and formal methods"]

  p01 --> p02
  p02 -.->|"recommended first"| p03
  p03 --> p04
  p03 --> p07
  p04 --> p07
  p05 --> p06
  p05 --> p07
  p02 --> p08
  p03 --> p08
  p04 --> p08
```

## CLI commands

```bash
plans [-C <dir>] check  [plan] [--plans <dir>] [--json] [--stale]     # validate schema, links, lifecycle, order, cycles, and staleness
plans [-C <dir>] ready  [plan] [--plans <dir>] [--json]               # group unblocked transitions into parallel waves
plans [-C <dir>] status [plan] [--open] [--stale] [--plans <dir>] [--json] # render portfolio totals and domain rollups
plans [-C <dir>] graph  [plan] [--plans <dir>] [--format mermaid|dot] # export the cross-plan dependency DAG
```
