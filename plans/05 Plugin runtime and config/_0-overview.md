---
state: proposed
needs:
  - wire-contract
  - errors-and-supervision
  - plugin-config-definitions
  - layered-merge-validation
  - nix-module-plugin-foundation
observed-commit: b784864
---

# Plugin runtime and config

## Observed state

Persistence in `agentelegraph` is limited to the in-process `SqliteStore` (`src/storage/sqlite/`) and test-only `InMemoryStore` (`src/storage/mod.rs`), while multiplexer integration is hardcoded in `src/launch/mux_title.rs` and `plugins/harnesses/opencode/agentelegraph.ts`.
Configuration (`src/config/`, `config/defaults.yaml`, `config/schema.yaml`) defines flat `storage.db_path`, `storage.busy_timeout_ms`, `launch.sync_mux_title`, and `launch.sync_cmux_workspace` keys and rejects nested maps past two levels.
No general stdio JSON-RPC 2.0 plugin runtime, unified `plugins:` YAML configuration schema, system-config merge layer, or base `services.agentelegraph.plugins` Nix module scaffolding exists in `nix/modules/`.

## Non-goals

- Multiplexer-specific `multiplexer/*` RPCs, bundled `cmux`/`tmux` extraction, and multiplexer conformance checks belong to [Multiplexer plugins](../06%20Multiplexer%20plugins/_0-overview.md).
- Storage-specific `storage/*` RPCs, async `StorageBackend` refactoring, `ExternalPluginStore`, storage conformance checks, and the external storage plugin authoring guide belong to [Storage plugins](../07%20Storage%20plugins/_0-overview.md).
- Rewriting `agentelegraph` itself from Rust into Clojure or Babashka is out of scope, although the wire protocol, configuration schema, and Nix module foundation remain strictly host-language-agnostic (see [_1-decisions.md](_1-decisions.md)).
- In-process Rust `cdylib` FFI loading (`dlopen`) and Wasm/Extism sandboxes are excluded because `agentelegraph` enforces `#![forbid(unsafe_code)]`, avoids Rust ABI coupling, requires multi-language plugins (Rust, Clojure, Babashka, TypeScript, shell), and needs local CLI, Unix-socket, and LMDB filesystem access (see [_1-decisions.md](_1-decisions.md)).
- Requiring external plugins to implement custom CLI flags for plugin settings is excluded in favor of passing an opaque `options` object in the `initialize` handshake.

## Rabbit holes

> [!WARNING]
> Do not parse or validate plugin-specific keys inside `options` maps within `agentelegraph`; only the target plugin validates its own `options` during `initialize`.

- Do not couple the stdio wire schema, CLI flags, or Nix `services.agentelegraph.plugins` interface to Rust-specific serialization idioms or assume single-binary hook hosting in a future JVM Clojure broker.
- Do not allow blocking stdio child-process I/O to run directly on Tokio reactor worker threads.
- Do not embed language-specific runtimes (JVM, GraalVM, Go, or SWI-Prolog) or external database engines into the Rust `agentelegraph` binary or its `Cargo.toml`.

## Architecture and domain split

This plan establishes the shared, domain-agnostic foundation that [Multiplexer plugins](../06%20Multiplexer%20plugins/_0-overview.md) and [Storage plugins](../07%20Storage%20plugins/_0-overview.md) build on independently, with zero dependency on query or unread-alert work:

- **Protocol:** versioned stdio JSON-RPC 2.0 / NDJSON wire contract (`initialize`, `health_check`, `shutdown`, typed `capabilities` map, opaque `options` delivery) and golden `serde_json` DTOs in `src/plugins/protocol.rs`.
- **Runtime:** structured error taxonomy (`domain`, `storage`, `multiplexer`, `plugin`) plus `SupervisedPluginClient` (long-lived crash-supervised child processes) and `OneShotPluginClient` (fast short-lived CLI/hook invocations) in `src/plugins/runtime.rs`.
- **Config:** unified `plugins:` YAML configuration definitions (`plugins.storage`, `plugins.multiplexer`, shared `ExternalPluginConfig`) in `config/defaults.yaml` and `config/schema.yaml`, plus recursive layered merging (`--system-config`, user config, env, CLI), per-leaf provenance, alias validation, and legacy key deprecation warnings.
- **Packaging:** base `services.agentelegraph.plugins` Nix module foundation in `nix/modules/` providing shared external-plugin submodule options (`package` resolved via `lib.getExe`), `--system-config` YAML generation via `pkgs.formats.yaml`, and plugin package closure wiring.

```mermaid
flowchart LR
  wire["Protocol (JSON-RPC wire contract)"]
  runtime["Runtime (errors and supervision)"]
  cfgdef["Config (unified plugins: definitions)"]
  cfgmerge["Config (layered merge and validation)"]
  nixbase["Packaging (Nix module foundation)"]

  wire --> runtime
  wire --> cfgdef
  cfgdef --> cfgmerge
  cfgmerge --> nixbase
```

See [_1-decisions.md](_1-decisions.md) for transport, framing, lifecycle, and Rust-versus-Clojure/Babashka host architecture trade-off rationale.

## Desired state

- A shared **General Plugin Layer** (`src/plugins/`) implements a versioned stdio JSON-RPC 2.0 / NDJSON transport (`initialize`, `health_check`, `shutdown`, structured typed errors) supporting both **long-lived supervised child processes** and **one-shot invocations**.
- Plugins declare typed capability domains in their `initialize` response (`{ name, version, capabilities: { storage?: ..., multiplexer?: ... } }`), allowing one general host runtime, config schema, and Nix module interface to serve multiple domains.
- Unified YAML configuration under `plugins:` (`config/defaults.yaml`, `config/schema.yaml`, `src/config/`) supports layered merging (shipped defaults, system config, user config, env, CLI flags), per-leaf provenance, strict schema validation with open `env` and `options` maps, and legacy key deprecation mapping.
- `nix/modules/common-options.nix`, `nix/modules/darwin.nix`, and `nix/modules/home-manager.nix` provide the shared `services.agentelegraph.plugins` option foundation, `pkgs.formats.yaml` `--system-config` generation, and `lib.getExe` package resolution so capability plans add domain-specific options with zero duplication.

### Check

- `cargo test` passes JSON-RPC 2.0 golden round-trip tests, `DomainError` wire bijection tests, mock-plugin supervision/timeout/restart/one-shot runtime tests, and layered config merge/provenance/validation tests.
- `agentelegraph config show --defaults` and `agentelegraph config schema` reflect the `plugins:` model with complete comment and schema parity tests passing.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Darwin/Home Manager module evaluation checks.
