# Plugin architecture decisions

This document records the architectural trade-offs behind the general plugin layer in [Plugin runtime and config](_0-overview.md) and its downstream capability plans ([Multiplexer plugins](../06%20Multiplexer%20plugins/_0-overview.md) and [Storage plugins](../07%20Storage%20plugins/_0-overview.md)).

## Transport and isolation: stdio JSON-RPC 2.0 subprocesses

### Prior art

The subprocess stdio JSON-RPC / framed-IPC pattern is battle-tested across developer tools and agent ecosystems:

- **LSP (Language Server Protocol):** newline- or header-framed JSON-RPC 2.0 over `stdin`/`stdout` with an `initialize` capability negotiation handshake and `stderr` reserved for logs.
- **MCP (Model Context Protocol):** JSON-RPC 2.0 NDJSON over `stdio` (already spoken natively by `agentelegraph`), with structured capability negotiation in `initialize`.
- **Nushell (`nu-plugin`):** out-of-process stdio plugins supporting both persistent and short-lived command invocations with versioned handshakes and zero host-ABI coupling.
- **HashiCorp (`go-plugin`):** out-of-process child-process plugins supervised by the host so plugin crashes never take down the host process.

### Alternatives considered

| Option | Strengths | Concrete constraint rejecting it |
| --- | --- | --- |
| **Subprocess stdio JSON-RPC 2.0 / NDJSON (chosen)** | Zero `unsafe` code; works in Rust, Clojure, Babashka, TypeScript, Go, or POSIX `sh`; automatic parent-child lifetime binding via pipes; full access to local CLIs (`cmux`, `tmux`), Unix sockets, and LMDB/Datalevin files; crashes stay isolated. | Small per-call IPC overhead (~0.1 ms for long-lived pipes, ~5–20 ms for one-shot native/shell plugins), mitigated by keeping SQLite built-in and using one-shot plugins only on human-latency CLI/hook paths. |
| **Wasm / Extism** | Sandboxed execution and portable bytecode across OSes. | Cannot directly invoke local host binaries (`cmux`, `tmux`), connect to host Unix sockets, or map LMDB files (Datalevin/Datahike) without custom host-function escape hatches that re-create a bespoke RPC layer; also excludes Babashka, JVM Clojure, and POSIX shell plugins. |
| **Dynamic libraries (`dlopen` / Rust `cdylib`)** | Zero serialization overhead in process. | Violates `#![forbid(unsafe_code)]` in `src/lib.rs`, breaks across Rust compiler versions due to the lack of a stable Rust ABI, turns plugin panics or memory faults into broker crashes, and excludes non-C-ABI runtimes. |
| **Unix domain sockets as primary transport** | Allows independent daemon lifecycles and multiple clients. | Requires socket path allocation, stale-socket cleanup, and permission hardening for every plugin, whereas stdio pipes bind process lifetime automatically; JSON-RPC 2.0 payloads remain transport-independent if a socket transport is ever added later. |

## Framing and crate selection: zero-dep `serde_json` envelope vs. `rpc-io`

`agentelegraph` already depends on `serde`, `serde_json`, and `tokio` (with `io-util` and `process`).
Implementing the JSON-RPC 2.0 NDJSON envelope (`Request`, `Response`, `RpcError`, `Notification`) directly with typed `serde` structs and `tokio::io::BufReader::read_line` takes ~120 lines of pure safe Rust, keeps the wire schema transparent and directly inspectable in `src/plugins/protocol.rs`, and avoids pulling in an opinionated transport crate (such as `rpc-io` or `jsonrpsee`) whose framing, error-data schema, or runtime assumptions could drift from the host-language-agnostic contract.

## Execution lifecycles: long-lived vs. one-shot

Different plugin domains have opposite latency and process-lifetime profiles:

- **Long-lived supervised child processes** fit stateful daemons (`storage` backends holding LMDB/SQLite/Datalog handles, or future persistent `multiplexer` event watchers): amortize process startup across thousands of RPCs, enforce per-request `timeout_ms`, stream `stderr` to `tracing`, restart with bounded backoff under `restart_policy: on-failure`, and shut down cleanly on broker exit.
- **One-shot invocations** fit stateless, infrequent CLI and hook calls (`agentelegraph launch`, `agentelegraph session-title`, `PostToolUse`/`SessionStart` hooks): spawn the plugin, send `initialize` (with `mode: "one-shot"`) followed by the capability request (`detect` or `set_title`), close `stdin`, read the response within a tight timeout, and exit without leaving background daemons behind.

Both modes speak the identical JSON-RPC 2.0 NDJSON wire schema so a single plugin executable can support either or both modes cleanly.

## Host implementation scenarios and dual-path portability

`agentelegraph` currently runs as a single Rust binary compiled with `tokio`, `axum`, and `rmcp` (`Cargo.toml`), serving both the long-lived Streamable HTTP MCP daemon and short-lived `PreToolUse` and `PostToolUse` client hook invocations (`src/hooks/`, `flake.nix`).
Rewriting or splitting `agentelegraph` in Clojure on the JVM, Clojure compiled with GraalVM `native-image`, or Babashka changes startup latency, memory footprint, MCP Streamable HTTP SDK availability, hook-invocation topology, and which storage engines can run in process versus out of process:

| Host Implementation | Startup &amp; Baseline RSS | MCP Streamable HTTP Server | Hot-Path Hook Latency | In-Process Storage Viability | Native Plugin Boundary |
| --- | --- | --- | --- | --- | --- |
| [Rust](https://www.rust-lang.org/) (current host) | Under 5 ms startup; ~5–15 MB RSS. | Official `rmcp` Streamable HTTP SDK over `tokio` and `axum`. | ✅<br/>Single binary serves both daemon and hooks in under 5 ms. | Compiled-in `rusqlite` SQLite (or pure-Rust CozoDB); Datahike, Datalevin, Dolt, and XTDB stay out of process. | `BrokerStore` / `StorageBackend` trait or enum plus stdio NDJSON plugins (`storage` and `multiplexer`). |
| [Clojure (JVM)](https://clojure.org/) | ~2–6 s cold JVM startup; ~150–500+ MB RSS (higher with XTDB 2.x Arrow buffers). | Wraps official Java MCP SDK via Ring/Jetty (`com.latacora/mcp-sdk`, incompatible with `http-kit` servlets) or third-party pure-Clojure `co.gaiwan/mcp-sdk`. | ❌<br/>Multi-second JVM startup requires splitting `agentelegraph hook` into a fast Babashka, Rust, or POSIX `sh` client. | Datahike, Datalevin, SQLite JDBC, and XTDB 1.x or 2.x run in process with zero IPC; Dolt and CozoDB stay out of process. | Clojure `defprotocol` plus `deps.edn`/Nix classpath composition alongside stdio NDJSON plugins. |
| [Clojure (GraalVM native-image)](https://www.graalvm.org/latest/reference-manual/native-image/) | ~10–100 ms startup; ~35–120 MB RSS (SubstrateVM, no JIT/Metaspace). | Pure-Clojure MCP over `http-kit` (`co.gaiwan/mcp-sdk` plus GraalVM reachability metadata); lacks an official `rmcp` equivalent. | ❌<br/>Larger binary/heap footprint and `native-image` config make keeping hooks in Babashka or POSIX `sh` simpler when DB libs are linked in. | Datahike (`libdatahike`/pure-Clojure stores) and Datalevin (with `liblmdb` native wiring) run in process; XTDB 1.x and 2.x cannot compile cleanly to `native-image`. | Clojure `defprotocol` in AOT build plus stdio NDJSON plugins for XTDB, Dolt, CozoDB, and multiplexers. |
| [Babashka](https://babashka.org/) (SCI) | ~10–30 ms pure SCI startup; ~100–300 ms when spawning a pod. | Limited SSE concurrency and no official MCP SDK; weak fit for a long-lived Streamable HTTP daemon. | ✅<br/>Ideal fast native CLI for `PreToolUse`, `PostToolUse`, `launch`, and one-shot multiplexer plugins. | Neither Datahike nor XTDB runs inside SCI; native storage uses pods (`pod-babashka-go-sqlite3`, `pod-huahaiy-datalevin`, `replikativ/datahike`). | Babashka pods (`babashka/pods` stdio bencode RPC) or stdio NDJSON plugins. |

### Host-portability invariants

- The general plugin wire protocol (`wire-contract`, `errors-and-supervision`) and black-box conformance suites remain strictly host-language-agnostic so external `storage` and `multiplexer` plugin binaries survive any host rewrite across Rust, JVM Clojure, GraalVM Clojure, or Babashka without modification.
- Host-dependent assumptions stay isolated to the host runtime rather than leaking into wire payloads, configuration keys, or Nix service schemas:
  - **In-process Datalog and bitemporal storage:** a Rust host delegates Datahike, Datalevin, Dolt, and XTDB over stdio NDJSON (keeping SQLite or CozoDB in process), whereas a JVM Clojure host embeds Datahike or XTDB 1.x/2.x behind a Clojure `defprotocol` with zero IPC and reserves stdio NDJSON for non-JVM stores such as Dolt and CozoDB.
  - **Single-binary versus split hook binary:** a Rust host serves both `agentelegraph serve` and `agentelegraph hook` from one binary, whereas a JVM Clojure (and heavy GraalVM Clojure) daemon splits hot-path hooks and one-shot multiplexer dispatch into a standalone fast Babashka or native client (`<30 ms`) referenced by plugin `hooks.json`.
  - **Host-native plugin composition alongside stdio:** a Clojure host supplements the stdio NDJSON boundary with an in-process `defprotocol` adapter compiled or composed via `deps.edn` and Nix, while a Babashka CLI or bridge leverages `babashka/pods` (bencode over stdio) in parallel with the JSON-RPC stdio protocol.

### Dual-path recommendations

- **Rust path (current host):** ship `SqliteStore` as the built-in zero-IPC default, recommend a GraalVM `native-image` Datahike (transaction-time), CozoDB (pure-Rust `Validity` time-travel), or Dolt (Git-for-SQL) stdio plugin when immutable or temporal history is needed, treat XTDB 1.x/2.x as an optional heavyweight JVM stdio plugin, and run `cmux`/`tmux` multiplexer plugins as fast one-shot stdio plugins.
- **Clojure and Babashka path:** run the long-lived Streamable HTTP daemon on JVM Clojure with in-process `defprotocol` adapters for Datahike or XTDB 1.x/2.x (paired with Ring/Jetty `com.latacora/mcp-sdk` or `co.gaiwan/mcp-sdk`) plus a Babashka or POSIX `sh` client for hot-path hooks and multiplexer plugins, or compile a GraalVM `native-image` Clojure daemon embedding Datahike/Datalevin with XTDB kept out of process over stdio, reserving Babashka for CLI tools, hooks, and one-shot plugins rather than the SSE daemon.
