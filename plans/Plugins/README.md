# Plugins

This plan establishes a two-layer out-of-process plugin architecture for `agentelegraph` so a single versioned stdio JSON-RPC 2.0 protocol, unified YAML configuration, shared conformance runner, and declarative Nix module model serve multiple typed capability domains.
Domain 1 (`storage`) preserves WAL-mode SQLite as the zero-overhead default while running external-repository storage backends (such as Datalevin, Datahike, CozoDB, Dolt, or XTDB) out of process.
Domain 2 (`multiplexer`) extracts `cmux` and `tmux` integration out of core Rust and OpenCode plugin code into external or bundled multiplexer plugins supporting bidirectional detection, title synchronization, and optional notifications or status badges, leaving only a minimal OSC 2 `/dev/tty` fallback in core.

## Domain boundaries

- **Core:** versioned stdio JSON-RPC 2.0 / NDJSON wire contract, `initialize` capability negotiation, dual long-lived supervised and one-shot execution modes, structured error mapping, unified `plugins:` YAML configuration, layered merging, and schema validation.
- **Storage:** storage-domain RPC operations (`register`, `send_message`, `drain_unread`, `list_sessions`, `prune_expired`, `health_metrics`, and capability-gated `revoke_message`), backend-agnostic async `StorageBackend` boundary with built-in SQLite, `ExternalPluginStore`, and broker startup/shutdown wiring.
- **Multiplexer:** bidirectional multiplexer-domain RPC operations (`detect`, `set_title`, optional `notify` and `status_badge`), bundled `cmux` and `tmux` plugins, session metadata coordinate enrichment, and removal of hardcoded `cmux`/`tmux` commands from core Rust and `plugins/opencode/agentelegraph.ts`.
- **Host:** comparative architecture and dual-path recommendations across Rust, Clojure on JVM, Clojure on GraalVM `native-image`, and Babashka hosts, isolating host-specific hook latency and in-process backend assumptions.
- **Conformance:** reusable black-box contract and differential property test suite covering both `storage` and `multiplexer` domains, plus the unified `agentelegraph plugin verify` CLI runner for external plugin repositories.
- **Packaging:** declarative `services.agentelegraph.plugins` Nix module options for external and bundled plugin packages, plus repository documentation covering Datalevin, immutable/temporal storage backends, multiplexer plugin authoring, and host architecture trade-offs.

```mermaid
flowchart LR
  core["Core (JSON-RPC wire, supervision, config)"]
  storage["Storage (SQLite default, external store, broker)"]
  multiplexer["Multiplexer (detect, set_title, cmux/tmux plugins)"]
  host["Host (Rust vs Clojure and Babashka scenarios)"]
  conformance["Conformance (shared suite and plugin verify CLI)"]
  packaging["Packaging (Nix modules and authoring guide)"]

  core --> storage
  core --> multiplexer
  core --> host
  storage --> conformance
  multiplexer --> conformance
  core --> packaging
  conformance --> packaging
  host --> packaging
```

See [_0-overview.md](_0-overview.md) for the goal contract and acceptance checks, and [_1-decisions.md](_1-decisions.md) for transport, framing, and lifecycle trade-off rationale.
