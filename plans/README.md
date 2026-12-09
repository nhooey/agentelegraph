# Project plans

This directory holds version-controlled declarative plan graphs under `plans/<plan>/`.
Each plan organizes work by domain rather than by task kind, keeping observed reality, timeless desired invariants, and concrete transition steps inside each node.

## Active plans

- [DRY and crate adoption](DRY%20and%20crate%20adoption/_0-overview.md): standalone preparatory cleanup adopting `tempfile` atomic writes and already-transitive `chrono` UTC formatting, unifying `/healthz` into `BrokerClient`, extracting a shared `McpHttpClient`, and deduplicating hook unwrapping, SQLite row decoding, and `src/bin/` helpers with zero net-new runtime crates.
- [Uniform query and outbound status](Uniform%20query%20and%20outbound%20status/_0-overview.md): uniform typed `Query` interface across CLI, HTTP, MCP, and storage, five-tool MCP consolidation (`register`, `query`, `send`, `revoke`, `wait`), and piggybacked live caller awareness on every command.
- [Unread timeout alerts](Unread%20timeout%20alerts/_0-overview.md): delayed "not-read" notifications for pending peer messages built on the uniform `query` and five-tool MCP `send` surface, with durable at-most-once alert scheduling, anti-loop safety invariants, and compact alert rendering.
- [Plugin runtime and config](Plugin%20runtime%20and%20config/_0-overview.md): general stdio JSON-RPC 2.0 / NDJSON wire contract, long-lived supervised and one-shot execution modes, structured error taxonomy, unified `plugins:` YAML configuration with layered merging, and base `services.agentelegraph.plugins` Nix module wiring.
- [Multiplexer plugins](Multiplexer%20plugins/_0-overview.md): bidirectional `multiplexer/*` capability contract (`detect`, `set_title`, optional `notify` and `status_badge`), bundled `cmux` and `tmux` plugins replacing hardcoded core/OpenCode invocations, `agentelegraph plugin verify` multiplexer conformance, and Nix module wiring.
- [Storage plugins](Storage%20plugins/_0-overview.md): `storage/*` capability contract aligned with the final `BrokerStore` surface (`mcp_sessions`, uniform `query`/`caller_awareness`, and unread-alert state), async `StorageBackend` boundary with built-in SQLite, supervised `ExternalPluginStore`, storage conformance and differential property suite, Nix module wiring, and external plugin authoring guide.

## Portfolio dependency map

`DRY and crate adoption` is a standalone preparatory plan (recommended ahead of `Uniform query and outbound status`, not a hard blocker), while two independent feature tracks execute in parallel before converging on `Storage plugins`:

```mermaid
flowchart LR
  dry["DRY and crate adoption"]
  query["Uniform query and outbound status"]
  alerts["Unread timeout alerts"]
  runtime["Plugin runtime and config"]
  mux["Multiplexer plugins"]
  storage["Storage plugins"]

  dry -.->|"recommended first"| query
  query --> alerts
  alerts --> storage
  query --> storage
  runtime --> mux
  runtime --> storage
```

## CLI commands

```bash
plans check --plans plans --stale          # validate schema, links, lifecycle, order, cycles, and staleness
plans ready --plans plans                  # group unblocked transitions into parallel waves
plans status --plans plans                 # render portfolio totals and domain rollups
plans graph --plans plans --format mermaid # export the cross-plan dependency DAG
```
