---
state: proposed
needs:
  - wire-contract
  - errors-and-supervision
  - host-implementation-scenarios
  - backend-definitions
  - layered-merge-validation
  - broker-store-boundary
  - external-plugin-store
  - broker-backend-selection
  - shared-conformance-suite
  - conformance-cli
  - nix-module-storage
  - external-plugin-guide
observed-commit: f78fe5c
---

# Storage plugins

## Observed state

Persistence in `agentelegraph` is limited to the in-process `SqliteStore` (`src/storage/sqlite.rs`) and test-only `InMemoryStore` (`src/storage/mod.rs`).
The single Rust binary also executes hot-path `PreToolUse` and `PostToolUse` hooks (`src/hooks/`, `flake.nix`), while configuration (`src/config/mod.rs`, `config/defaults.yaml`, `config/schema.yaml`) defines only flat `storage.db_path` and `storage.busy_timeout_ms` keys and rejects nested maps past two levels.
`StorageError` embeds `rusqlite::Error` directly, `BrokerStore` methods are synchronous under a `tokio::sync::Mutex`, and `nix/common-options.nix` exposes only `--db-path` without a way to declare external plugin packages.

## Non-goals

- Rewriting `agentelegraph` itself from Rust into Clojure or Babashka is out of scope for this plan, although the wire protocol, conformance suite, and Nix configuration model remain host-portable and document both implementation paths explicitly.
- Multi-broker shared clustering or distributed `WakeupHub` synchronization across multiple `agentelegraph serve` processes remains out of scope because wakeups and `ChannelRegistry` streams live in-process in `BrokerService`.
- In-process Rust `cdylib` FFI loading is excluded so storage plugins avoid Rust ABI coupling and support arbitrary languages.
- Requiring external storage plugins to implement custom CLI flags for backend settings is excluded in favor of passing an opaque `options` map in the initialization handshake.

## Rabbit holes

- Do not parse or validate backend-specific keys inside `storage.backends.<alias>.options` within `agentelegraph`; only the selected plugin validates its own options during initialization.
- Do not couple the stdio wire schema, CLI flags, or Nix `services.agentelegraph.storage` interface to Rust-specific serialization idioms or assume single-binary hook hosting in a future JVM Clojure broker.
- Do not allow blocking stdio child-process I/O to run directly on Tokio reactor worker threads inside `BrokerService`.
- Do not embed language-specific runtimes (JVM, GraalVM, Go, or SWI-Prolog) or external database engines into the Rust `agentelegraph` binary or its `Cargo.toml`.

## Desired state

- `agentelegraph` ships `sqlite` as its built-in zero-IPC default backend behind a backend-agnostic storage boundary.
- External storage plugins written in any language (such as a Clojure plus Datalog over LMDB Datalevin binary compiled with GraalVM `native-image`, or Datahike, CozoDB, Dolt, and XTDB backends) run out of process over a host-language-agnostic stdio NDJSON protocol with typed error mapping, bounded request timeouts, and crash supervision, ensuring external plugins survive any host rewrite between Rust and Clojure or Babashka.
- Host-implementation analysis (`host-implementation-scenarios`) explicitly specifies assumptions and crisp backend/hook recommendations for both the current Rust host and potential Clojure (JVM or GraalVM `native-image`) and Babashka hosts.
- Configuration follows shipped defaults with `storage.backend` selecting an alias from `storage.backends.<alias>` and forwards opaque backend `options` (such as `{ db_path: "~/.local/share/agentelegraph/datalevin" }`) in the `hello` handshake.
- `agentelegraph storage-conformance` runs the identical black-box contract and differential property test suite against `InMemoryStore`, `SqliteStore`, and any external storage plugin executable.
- `services.agentelegraph.storage` in the Darwin and Home Manager Nix modules wires external flake plugin packages declaratively without manual `/nix/store` paths.

### Check

- `agentelegraph config show --defaults` and `agentelegraph config schema` reflect the `storage.backend` and `storage.backends` model with complete comment and schema parity tests passing.
- `cargo test` passes the shared conformance suite against `InMemoryStore`, `SqliteStore`, and an external subprocess plugin fixture.
- `agentelegraph storage-conformance` verifies a standalone external plugin binary end to end including persistence across restart.
- `docs/host-architecture.md` and `README.md` clearly document both the Rust path and the Clojure/Babashka path recommendations alongside the verified storage backend trade-off matrix.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Darwin/Home Manager module evaluation checks.
