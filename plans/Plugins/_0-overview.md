---
state: proposed
needs:
  - wire-contract
  - errors-and-supervision
  - plugin-config-definitions
  - layered-merge-validation
  - storage-capability-contract
  - broker-store-boundary
  - external-storage-store
  - broker-backend-selection
  - multiplexer-capability-contract
  - bundled-cmux-and-tmux-plugins
  - host-implementation-scenarios
  - shared-conformance-suite
  - plugin-verify-cli
  - nix-module-plugins
  - external-plugin-guide
observed-commit: a92ea30
---

# Plugins

## Observed state

Persistence in `agentelegraph` is limited to the in-process `SqliteStore` (`src/storage/sqlite.rs`) and test-only `InMemoryStore` (`src/storage/mod.rs`), while `StorageError` embeds `rusqlite::Error` directly and `BrokerStore` methods are synchronous under a `tokio::sync::Mutex` in `BrokerService` (`src/broker/mod.rs`).
Multiplexer integration is hardcoded in two separate places: `src/launch/mux_title.rs` shells out directly to `cmux rename-tab`, `cmux rename-workspace`, and `tmux rename-window`, and `plugins/opencode/agentelegraph.ts` duplicates those `cmux` and `tmux` invocations while providing no mechanism to inspect multiplexer coordinates (`workspace`, `group`, `surface`, `title`) for broker session metadata.
Configuration (`src/config/mod.rs`, `config/defaults.yaml`, `config/schema.yaml`) defines flat `storage.db_path`, `storage.busy_timeout_ms`, `launch.sync_mux_title`, and `launch.sync_cmux_workspace` keys and rejects nested maps past two levels.
The single Rust binary serves both the long-lived daemon and hot-path hooks (`src/hooks/`, `flake.nix`), and `nix/common-options.nix` exposes only `--db-path` with no way to declare external plugin packages.

## Non-goals

- Rewriting `agentelegraph` itself from Rust into Clojure or Babashka is out of scope for this plan, although the wire protocol, conformance suite, and Nix configuration model remain strictly host-portable and document both implementation paths explicitly.
- Multi-broker shared clustering or distributed `WakeupHub` synchronization across multiple `agentelegraph serve` processes remains out of scope because wakeups and `ChannelRegistry` streams live in-process in `BrokerService`.
- In-process Rust `cdylib` FFI loading (`dlopen`) and Wasm/Extism sandboxes are excluded because `agentelegraph` enforces `#![forbid(unsafe_code)]`, avoids Rust ABI coupling, requires multi-language plugins (Rust, Clojure, Babashka, TypeScript, shell), and needs local CLI, Unix-socket, and LMDB filesystem access for `cmux`, `tmux`, and Datalevin (see [_1-decisions.md](_1-decisions.md)).
- Requiring external plugins to implement custom CLI flags for plugin settings is excluded in favor of passing an opaque `options` object in the `initialize` handshake.
- Replacing the `tmux` test harness inside `src/bin/check_agy_workarounds/` or `tools/agentelegraph-mux-e2e` is out of scope because those developer test drivers intentionally orchestrate isolated multiplexer servers.
- Reorganizing repository directories under `plugins/` (`plugins/harnesses/`, `plugins/storage/`, `plugins/multiplexers/`) is coordinated with [Repository and module layout](../Repository%20and%20module%20layout/README.md).

## Rabbit holes

- Do not parse or validate plugin-specific keys inside `options` maps within `agentelegraph`; only the target plugin validates its own `options` during `initialize`.
- Do not couple the stdio wire schema, CLI flags, or Nix `services.agentelegraph.plugins` interface to Rust-specific serialization idioms or assume single-binary hook hosting in a future JVM Clojure broker.
- Do not allow blocking stdio child-process I/O to run directly on Tokio reactor worker threads inside `BrokerService`.
- Do not embed language-specific runtimes (JVM, GraalVM, Go, or SWI-Prolog) or external database engines into the Rust `agentelegraph` binary or its `Cargo.toml`.
- Do not block `agentelegraph launch`, `agentelegraph session-title`, or agent hooks when a multiplexer plugin is missing, slow, or fails; multiplexer calls stay strictly best-effort under tight one-shot timeouts with clean OSC 2 `/dev/tty` fallback.

## Desired state

- A shared **General Plugin Layer** (`src/plugins/`) implements a versioned stdio JSON-RPC 2.0 / NDJSON transport (`initialize`, `health_check`, `shutdown`, structured typed errors) supporting both **long-lived supervised child processes** (storage daemons, persistent multiplexer watchers) and **one-shot invocations** (fast CLI and hook calls).
- Plugins declare typed capability domains in their `initialize` response (`{ name, version, capabilities: { storage?: ..., multiplexer?: ... } }`), allowing one general host runtime, config schema, Nix module interface, and conformance CLI to serve multiple domains.
- **Storage capability:** `agentelegraph` ships built-in `sqlite` as its zero-IPC default behind an async backend-agnostic `StorageBackend` boundary while running external storage plugins (such as GraalVM `native-image` Datalevin, Datahike, CozoDB, Dolt, or XTDB) out of process with opaque `options` delivery, bounded timeouts, and crash supervision.
- **Multiplexer capability:** `cmux` and `tmux` integration moves out of `src/launch/mux_title.rs` and `plugins/opencode/agentelegraph.ts` into external or bundled multiplexer plugins supporting bidirectional `detect` (`{ mux, workspace, group, surface, title, metadata }`), `set_title`, and optional `notify` and `status_badge` capabilities, leaving only a minimal built-in OSC 2 `/dev/tty` fallback in core and zero hardcoded `cmux` or `tmux` commands in core Rust or OpenCode plugin code.
- Unified YAML configuration under `plugins:` (`config/defaults.yaml`, `config/schema.yaml`, `src/config/`) supports layered merging (shipped defaults, system config, user config, env, CLI flags), per-leaf provenance, strict schema validation, and legacy key deprecation mapping.
- `agentelegraph plugin verify` runs the shared black-box conformance and differential property test suite against any external `storage` or `multiplexer` plugin executable.
- `services.agentelegraph.plugins` in the Darwin and Home Manager Nix modules wires external and bundled plugin flake packages declaratively via `lib.getExe` without manual `/nix/store` paths.

### Check

- `agentelegraph config show --defaults` and `agentelegraph config schema` reflect the `plugins:` model with complete comment and schema parity tests passing.
- `cargo test` passes the shared conformance suite against `InMemoryStore`, `SqliteStore`, an external storage plugin fixture, and bundled `cmux` and `tmux` multiplexer plugin fixtures.
- `agentelegraph plugin verify` verifies standalone external `storage` and `multiplexer` plugin binaries end to end including storage persistence across restart.
- No hardcoded `cmux` or `tmux` CLI invocations remain in `src/launch/`, `src/hooks/`, `src/cli/`, or `plugins/opencode/agentelegraph.ts`.
- `docs/plugin-protocol.md`, `docs/host-architecture.md`, and `README.md` document the general protocol, both domains, host-architecture dual-path recommendations, and the storage backend trade-off matrix.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Darwin/Home Manager module evaluation checks.
