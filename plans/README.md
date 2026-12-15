# Project plans

This directory holds version-controlled declarative plan graphs under `plans/<plan>/`, ordered with zero-padded prefixes in ideal implementation order.
Each plan organizes work by domain rather than by task kind, keeping observed reality, timeless desired invariants, and concrete transition steps inside each node.

## Active plans

| Plan | Ownership boundary |
| --- | --- |
| [02 DRY and crate adoption](02%20DRY%20and%20crate%20adoption/_0-overview.md) | Preparatory cleanup adopting `tempfile`, `which`, `chrono`, `shlex`, `wildmatch`, `anstyle-parse`, `etcetera`, `humantime`, `textwrap`, and `comfy-table`, unifying `/healthz` into `BrokerClient`, extracting `McpHttpClient`, deduplicating hooks, SQLite row decoding, and `src/bin/` helpers, introducing explicit state machines, typed domain wrappers, and an internal `HarnessAdapter` trait, and splitting large flat modules into nested directories. |
| [03 Deterministic guardrails](03%20Deterministic%20guardrails/_0-overview.md) | Fast, high-ROI guardrails and test-suite speedups protecting downstream plans: `clippy.toml` disallowed APIs, `cargo-machete` and `cargo-deny` Nix checks, `proptest` differential `InMemoryStore`/`SqliteStore` parity and chunk-boundary fuzzing, `insta` golden snapshots, `cargo-nextest` (local and `craneLib.cargoNextest` unoptimized Nix checks), single-binary integration consolidation, `tokio::time::pause()` virtual time, and in-memory SQLite tests. |
| [04 Uniform query and outbound status](04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) | Uniform typed `Query` interface across CLI, HTTP, MCP, and storage, five-tool MCP consolidation (`register`, `query`, `send`, `revoke`, `wait`), and piggybacked live caller awareness on every command. |
| [05 Unread timeout alerts](05%20Unread%20timeout%20alerts/_0-overview.md) | Delayed "not-read" notifications for pending peer messages built on the uniform `query` and five-tool MCP `send` surface, with durable at-most-once alert scheduling, anti-loop safety invariants, and compact alert rendering. |
| [06 Plugin runtime and config](06%20Plugin%20runtime%20and%20config/_0-overview.md) | General stdio JSON-RPC 2.0 / NDJSON wire contract, long-lived supervised and one-shot execution modes, structured error taxonomy, unified `plugins:` YAML configuration with layered merging, and base `services.agentelegraph.plugins` Nix module wiring. |
| [07 Multiplexer plugins](07%20Multiplexer%20plugins/_0-overview.md) | Bidirectional `multiplexer/*` capability contract (`detect`, `set_title`, optional `notify` and `status_badge`), bundled `cmux` and `tmux` plugins replacing hardcoded core/OpenCode invocations, `agentelegraph plugin verify` multiplexer conformance, and Nix module wiring. |
| [08 Storage plugins](08%20Storage%20plugins/_0-overview.md) | `storage/*` capability contract aligned with the final `BrokerStore` surface (`mcp_sessions`, uniform `query`/`caller_awareness`, and unread-alert state), async `StorageBackend` boundary with built-in SQLite, supervised `ExternalPluginStore`, storage conformance and differential property suite, Nix module wiring, and external plugin authoring guide. |
| [09 Long-tail verification and formal methods](09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md) | Independent pick-and-choose deep verification investments placed intentionally last: `crates/agentelegraph-core` workspace boundary, embedded `stateright` protocol models, seeded virtual-clock Deterministic Simulation Testing (DST), and targeted `cargo-mutants` plus fixture-based skill/hook evals. |
| [10 Peer conversation ID and transcript metadata](10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md) | Optional `conversation_id` and extensible session `metadata` persisted on `register` and returned by `list_sessions` / `query`, automatic harness injection (`ANTIGRAVITY_CONVERSATION_ID`, Claude Code, OpenCode, Codex), coordinator transcript and `cmux` / `agentree-statusline` correlation without `--mode auto`, and local loopback-only privacy guardrails. |
| [11 Programmatic and low-turn messaging](11%20Programmatic%20and%20low-turn%20messaging/_0-overview.md) | Zero- and one-turn hook and launch pre-registration (`POST /sessions/register`, Antigravity `PreToolUse` `"overwrite"` and async `PreInvocation` title sync, Claude Code, OpenCode, Codex), race-free parallel `register` + `wait_for_message` binding (`BindBarrier`), zero-LLM broker-restart reconnect proxy (`agentelegraph mcp-proxy`), one-call synchronous `send_message` reply waits (`wait_reply_seconds`) and CLI write/wait fast-paths, zero-echo programmatic rendering (`metadata.user_markdown` and `PostToolUse` `systemMessage`), and canary-tracked event-driven Antigravity push delivery. |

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
```

## CLI commands

```bash
plans [-C <dir>] check  [plan] [--plans <dir>] [--json] [--stale]     # validate schema, links, lifecycle, order, cycles, and staleness
plans [-C <dir>] ready  [plan] [--plans <dir>] [--json]               # group unblocked transitions into parallel waves
plans [-C <dir>] status [plan] [--open] [--stale] [--plans <dir>] [--json] # render portfolio totals and domain rollups
plans [-C <dir>] graph  [plan] [--plans <dir>] [--format mermaid|dot] # export the cross-plan dependency DAG
```
