---
state: proposed
needs:
  - plugin-wire-runtime
  - plugin-config-definitions
  - layered-merge-validation
  - nix-module-plugin-foundation
observed-commit: 9c9f6b6
---

# Plugin runtime and config

## Observed state

`docs/plugin-protocol.md` already specifies the v1 stdio JSON-RPC 2.0 wire contract, `config/defaults.yaml` and `src/config/model.rs` already declare the unified `plugins.storage` and `plugins.multiplexer` configuration structs backed by `cli-plugin-config`, and `src/plugins/` was removed in commit `68c2bc3` until a concrete plugin domain consumes it.
Persistence in `agentelegraph` stays in-process (`SqliteStore` and test `InMemoryStore`), multiplexer title sync stays hardcoded in `src/launch/mux_title.rs` and `plugins/opencode/agentelegraph.ts`, `src/config/` lacks `--system-config` layering and plugin alias validation, and `nix/modules/` lacks `services.agentelegraph.plugins` scaffolding.

## Non-goals

- Multiplexer-specific `multiplexer/*` RPCs, bundled `cmux`/`tmux` extraction, and multiplexer conformance checks belong to [Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md).
- Storage-specific `storage/*` RPCs, async `StorageBackend` refactoring, `ExternalPluginStore`, storage conformance checks, and the external storage plugin authoring guide belong to [Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- Rewriting `agentelegraph` itself from Rust into Clojure or Babashka is out of scope, although the wire protocol, configuration schema, and Nix module foundation stay strictly host-language-agnostic (see [_1-decisions.md](_1-decisions.md)).
- In-process Rust `cdylib` FFI loading (`dlopen`) and Wasm/Extism sandboxes are excluded because `agentelegraph` enforces `#![forbid(unsafe_code)]`, avoids Rust ABI coupling, requires multi-language plugins (Rust, Clojure, Babashka, TypeScript, shell), and needs local CLI, Unix-socket, and LMDB filesystem access (see [_1-decisions.md](_1-decisions.md)).
- Requiring external plugins to implement custom CLI flags for plugin settings is excluded in favor of passing an opaque `options` object in the `initialize` handshake.

## Rabbit holes

> [!WARNING]
> Do not parse or validate plugin-specific keys inside `options` maps within `agentelegraph`; only the target plugin validates its own `options` during `initialize`.

- Do not land an unreferenced `src/plugins/` runtime ahead of a consuming plugin domain (Plan `07` or Plan `08`), avoiding dead-code churn like `68c2bc3`.
- Do not couple the stdio wire schema, CLI flags, or Nix `services.agentelegraph.plugins` interface to Rust-specific serialization idioms or assume single-binary hook hosting in a future JVM Clojure broker.
- Do not allow blocking stdio child-process I/O to run directly on Tokio reactor worker threads.
- Do not embed language-specific runtimes (JVM, GraalVM, Go, or SWI-Prolog) or external database engines into the Rust `agentelegraph` binary or its `Cargo.toml`.

## Architecture and domain split

This plan establishes the shared, domain-agnostic foundation that [Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md) and [Storage plugins](../08%20Storage%20plugins/_0-overview.md) build on independently, with zero dependency on query or unread-alert work:

- **Config (definitions landed; layering open):** unified `plugins:` YAML configuration definitions (`plugins.storage`, `plugins.multiplexer`, shared `ExternalPluginConfig`) already live in `config/defaults.yaml` and `src/config/model.rs` on top of `cli-plugin-config`; `layered-merge-validation` adds `--system-config` layering, plugin alias cross-reference checks, `--storage-backend`, and legacy key deprecation bridging.
- **Runtime:** consolidated v1 stdio JSON-RPC 2.0 / NDJSON protocol DTOs, structured error taxonomy (`domain`, `storage`, `multiplexer`, `plugin`), `SupervisedPluginClient`, and `OneShotPluginClient` in `src/plugins/` matching `docs/plugin-protocol.md`, introduced alongside the first consuming plugin domain.
- **Packaging:** base `services.agentelegraph.plugins` Nix module foundation in `nix/modules/` providing shared external-plugin submodule options (`package` resolved via `lib.getExe`), `--system-config` YAML generation via `pkgs.formats.yaml`, plugin package closure wiring, and eval checks in `dev/checks/modules.nix`.

```mermaid
flowchart LR
  cfgdef["Config (unified plugins: definitions)"]
  cfgmerge["Config (system-config and alias validation)"]
  runtime["Runtime (wire protocol and supervision)"]
  nixbase["Packaging (Nix module foundation)"]

  cfgdef --> cfgmerge
  cfgmerge --> nixbase
```

See [_1-decisions.md](_1-decisions.md) for transport, framing, lifecycle, and Rust-versus-Clojure/Babashka host architecture trade-off rationale.

## Desired state

- A shared **General Plugin Layer** (`src/plugins/`) implements a versioned stdio JSON-RPC 2.0 / NDJSON transport (`initialize`, `health_check`, `shutdown`, structured typed errors) supporting both **long-lived supervised child processes** and **one-shot invocations**.
- Plugins declare typed capability domains in their `initialize` response (`{ name, version, capabilities: { storage?: ..., multiplexer?: ... } }`), allowing one general host runtime, config schema, and Nix module interface to serve multiple domains.
- Unified YAML configuration under `plugins:` (`config/defaults.yaml`, `config/schema.yaml`, `src/config/`) supports layered merging via `cli-plugin-config` (shipped defaults, system config, user config, `AGENTELEGRAPH__*` env vars, CLI flags), alias validation, open `env` and `options` maps, and legacy key deprecation mapping.
- `nix/modules/common-options.nix`, `nix/modules/darwin.nix`, and `nix/modules/home-manager.nix` provide the shared `services.agentelegraph.plugins` option foundation, `pkgs.formats.yaml` `--system-config` generation, and `lib.getExe` package resolution so capability plans add domain-specific options with zero duplication.

### Check

- `cargo test --workspace` passes JSON-RPC 2.0 golden round-trip tests, `DomainError` wire bijection tests, mock-plugin supervision/timeout/restart/one-shot runtime tests, and system-config/alias validation tests.
- `agentelegraph config print-default`, `agentelegraph config check`, and `agentelegraph config schema` reflect the `plugins:` model with complete comment and schema parity tests passing.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Darwin/Home Manager module evaluation checks in `dev/checks/modules.nix`.
