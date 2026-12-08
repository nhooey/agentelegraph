---
state: proposed
needs:
  - wire-contract
touches:
  - docs/host-architecture.md
observed-commit: a92ea30
---

# Host implementation scenarios and dual-path recommendations

## Observed state

`agentelegraph` runs as a single Rust binary compiled with `tokio`, `axum`, and `rmcp` (`Cargo.toml`), serving both the long-lived Streamable HTTP MCP daemon and short-lived `PreToolUse` and `PostToolUse` client hook invocations (`src/hooks/`, `flake.nix`).
Rewriting or splitting `agentelegraph` in Clojure on the JVM, Clojure compiled with GraalVM `native-image`, or Babashka changes startup latency, memory footprint, MCP Streamable HTTP SDK availability, hook-invocation topology, and which storage engines can run in process versus out of process:

| Host Implementation | Startup &amp; Baseline RSS | MCP Streamable HTTP Server | Hot-Path Hook Latency | In-Process Storage Viability | Native Plugin Boundary |
| --- | --- | --- | --- | --- | --- |
| [Rust](https://www.rust-lang.org/) (current host) | Under 5 ms startup; ~5–15 MB RSS. | Official `rmcp` Streamable HTTP SDK over `tokio` and `axum`. | ✅<br/>Single binary serves both daemon and hooks in under 5 ms. | Compiled-in `rusqlite` SQLite (or pure-Rust CozoDB); Datahike, Datalevin, Dolt, and XTDB stay out of process. | `BrokerStore` / `StorageBackend` trait or enum plus stdio NDJSON plugins (`storage` and `multiplexer`). |
| [Clojure (JVM)](https://clojure.org/) | ~2–6 s cold JVM startup; ~150–500+ MB RSS (higher with XTDB 2.x Arrow buffers). | Wraps official Java MCP SDK via Ring/Jetty (`com.latacora/mcp-sdk`, incompatible with `http-kit` servlets) or third-party pure-Clojure `co.gaiwan/mcp-sdk`. | ❌<br/>Multi-second JVM startup requires splitting `agentelegraph hook` into a fast Babashka, Rust, or POSIX `sh` client. | Datahike, Datalevin, SQLite JDBC, and XTDB 1.x or 2.x run in process with zero IPC; Dolt and CozoDB stay out of process. | Clojure `defprotocol` plus `deps.edn`/Nix classpath composition alongside stdio NDJSON plugins. |
| [Clojure (GraalVM native-image)](https://www.graalvm.org/latest/reference-manual/native-image/) | ~10–100 ms startup; ~35–120 MB RSS (SubstrateVM, no JIT/Metaspace). | Pure-Clojure MCP over `http-kit` (`co.gaiwan/mcp-sdk` plus GraalVM reachability metadata); lacks an official `rmcp` equivalent. | ❌<br/>Larger binary/heap footprint and `native-image` config make keeping hooks in Babashka or POSIX `sh` simpler when DB libs are linked in. | Datahike (`libdatahike`/pure-Clojure stores) and Datalevin (with `liblmdb` native wiring) run in process; XTDB 1.x and 2.x cannot compile cleanly to `native-image`. | Clojure `defprotocol` in AOT build plus stdio NDJSON plugins for XTDB, Dolt, CozoDB, and multiplexers. |
| [Babashka](https://babashka.org/) (SCI) | ~10–30 ms pure SCI startup; ~100–300 ms when spawning a pod. | Limited SSE concurrency and no official MCP SDK; weak fit for a long-lived Streamable HTTP daemon. | ✅<br/>Ideal fast native CLI for `PreToolUse`, `PostToolUse`, `launch`, and one-shot multiplexer plugins. | Neither Datahike nor XTDB runs inside SCI; native storage uses pods (`pod-babashka-go-sqlite3`, `pod-huahaiy-datalevin`, `replikativ/datahike`). | Babashka pods (`babashka/pods` stdio bencode RPC) or stdio NDJSON plugins. |

## Desired state

- The general plugin wire protocol (`wire-contract`, `errors-and-supervision`) and black-box conformance suite (`shared-conformance-suite`, `plugin-verify-cli`) remain strictly host-language-agnostic so external `storage` and `multiplexer` plugin binaries survive any host rewrite across Rust, JVM Clojure, GraalVM Clojure, or Babashka without modification.
- Assumptions that change by host language are isolated to the host runtime and documented explicitly rather than encoded into wire payloads, configuration keys, or Nix service schemas:
  - **In-process Datalog and bitemporal storage:** a Rust host delegates Datahike, Datalevin, Dolt, and XTDB over stdio NDJSON (keeping SQLite or CozoDB in process), whereas a JVM Clojure host embeds Datahike or XTDB 1.x/2.x behind a Clojure `defprotocol` with zero IPC and reserves stdio NDJSON for non-JVM stores such as Dolt and CozoDB.
  - **Single-binary versus split hook binary:** a Rust host serves both `agentelegraph serve` and `agentelegraph hook` from one binary, whereas a JVM Clojure (and heavy GraalVM Clojure) daemon splits hot-path hooks and one-shot multiplexer dispatch into a standalone fast Babashka or native client (`<30 ms`) referenced by plugin `hooks.json`.
  - **Host-native plugin composition alongside stdio:** a Clojure host supplements the stdio NDJSON boundary with an in-process `defprotocol` adapter compiled or composed via `deps.edn` and Nix, while a Babashka CLI or bridge leverages `babashka/pods` (bencode over stdio) in parallel with the JSON-RPC stdio protocol.
- Architectural guidance establishes crisp recommendations per host path:
  - **Rust path (current host):** ship `SqliteStore` as the built-in zero-IPC default, recommend a GraalVM `native-image` Datahike (transaction-time), CozoDB (pure-Rust `Validity` time-travel), or Dolt (Git-for-SQL) stdio plugin when immutable or temporal history is needed, treat XTDB 1.x/2.x as an optional heavyweight JVM stdio plugin, and run `cmux`/`tmux` multiplexer plugins as fast one-shot stdio plugins.
  - **Clojure and Babashka path:** run the long-lived Streamable HTTP daemon on JVM Clojure with in-process `defprotocol` adapters for Datahike or XTDB 1.x/2.x (paired with Ring/Jetty `com.latacora/mcp-sdk` or `co.gaiwan/mcp-sdk`) plus a Babashka or POSIX `sh` client for hot-path hooks and multiplexer plugins, or compile a GraalVM `native-image` Clojure daemon embedding Datahike/Datalevin with XTDB kept out of process over stdio, reserving Babashka for CLI tools, hooks, and one-shot plugins rather than the SSE daemon.
- `docs/host-architecture.md` records the host comparison matrix, changing assumptions, and dual-path recommendations in repository documentation.

## Transition

- Create `docs/host-architecture.md` capturing the verified Rust versus Clojure (JVM), Clojure (GraalVM `native-image`), and Babashka comparison matrix, explicit host-dependent assumptions, and recommendations for both Rust and Clojure implementations.
- Link `docs/host-architecture.md` from `docs/plugin-protocol.md` and `README.md` (when `external-plugin-guide` lands).
