# Plugin architecture decisions

This document records the architectural trade-offs behind the general plugin layer in [Plugins](README.md).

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
