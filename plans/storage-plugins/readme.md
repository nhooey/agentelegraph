# Storage plugins

This plan decomposes storage backend extensibility into six orthogonal domain workstreams so `agentelegraph` keeps WAL-mode SQLite as its zero-overhead default while running external-repository storage backends out of process and keeping the plugin contract portable across Rust and Clojure or Babashka host implementations.

## Domain boundaries

- **Protocol:** language-agnostic versioned stdio NDJSON wire contract, capability negotiation, opaque backend options delivery, typed error mapping, and child-process supervision rules independent of host language.
- **Host:** comparative architecture and dual-path recommendations across Rust, Clojure on JVM, Clojure on GraalVM `native-image`, and Babashka hosts, isolating host-specific hook latency and in-process backend assumptions.
- **Configuration:** shipped defaults, JSON Schema generation, layered merging, strict key and alias validation, and named backend definitions keyed by alias.
- **Runtime:** backend-agnostic storage boundary decoupling SQLite specifics, supervised child-process plugin runner, and broker startup wiring.
- **Conformance:** reusable black-box contract and differential property test suite plus a CLI runner for external plugin repositories.
- **Packaging:** declarative Nix module options for external plugin packages and repository documentation covering Datalevin, immutable/temporal backends, and host architecture trade-offs.

```mermaid
flowchart LR
  protocol["Protocol (wire contract and supervision)"]
  host["Host (Rust vs Clojure and Babashka scenarios)"]
  config["Configuration (YAML schema and layers)"]
  runtime["Runtime (SQLite default and external runner)"]
  conformance["Conformance (shared suite and CLI)"]
  packaging["Packaging (Nix modules and guide)"]

  protocol --> host
  protocol --> runtime
  config --> runtime
  runtime --> conformance
  config --> packaging
  conformance --> packaging
  host --> packaging
```
