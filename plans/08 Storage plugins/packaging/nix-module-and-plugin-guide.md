---
state: proposed
needs:
  - storage-conformance-and-verify
touches:
  - nix/modules/common-options.nix
  - nix/checks/modules.nix
  - README.md
  - docs/plugin-protocol.md
  - docs/host-architecture.md
observed-commit: b784864
---

# Nix module storage plugin wiring and external plugin guide

## Observed state

`nix/modules/common-options.nix` exposes no `services.agentelegraph.plugins.storage` options to declare external storage plugin packages, and `README.md` documents only SQLite defaults without guidance on configuring external storage backends or authoring an external plugin repository.
Choosing among candidate external storage backends (such as Datalevin, Datahike, XTDB, CozoDB, Dolt, TerminusDB, or append-only SQLite) carries distinct trade-offs around temporal history, GraalVM `native-image` viability, and memory footprint:

| Backend | Language / Engine | Temporal / Bitemporal Semantics | Native Binary Viability | Footprint / RSS Profile |
| --- | --- | --- | --- | --- |
| [Built-in SQLite](https://sqlite.org/) | Rust (`rusqlite` + WAL SQLite) | Current-state only by default.<br/>Append-only or trigger history tables plus schema-modeled `valid_from`/`valid_to` emulate temporal/bitemporal logs. | ✅<br/>Compiled directly into `agentelegraph` with zero IPC overhead. | Very small (few MB RSS). |
| [Datalevin](https://github.com/juji-io/datalevin) | Clojure + Datalog/KV over `dlmdb` (LMDB) | Current-state only.<br/>Deliberately omits Datomic-style `as-of` / `history`; updates and retractions overwrite or delete in place unless modeled in attributes. | ✅<br/>Official GraalVM `native-image` (`dtlv` / static `musl` builds). | Native binary tens of MB.<br/>Low-to-mid tens of MB baseline RSS; OS page cache backs `mmap` LMDB. |
| [Datahike](https://github.com/replikativ/datahike) | Clojure + Datalog over `konserve` (`:file` or `datahike-lmdb`) | Native transaction-time history (`:keep-history? true`, `as-of`, `since`, `history`).<br/>Valid-time is schema-modeled rather than automatic dual-axis bitemporal. | ✅<br/>Official GraalVM `native-image` (`dthk` CLI and `libdatahike` C library); `datahike-lmdb` uses Java 22+ Panama FFI / `liblmdb` native libs. | Tens of MB native binary and baseline RSS under SubstrateVM Serial GC; scales with datom cache settings. |
| [CozoDB](https://github.com/cozodb/cozo) | Rust embedded Datalog over SQLite, RocksDB, or memory | Per-relation time-travel via trailing `Validity` key (`[timestamp, assert_bool]`, `@ timestamp`).<br/>Dual-axis bitemporal requires a schema attribute for the second axis. | ✅<br/>Pure native Rust library/binary (optional C++ RocksDB linkage or pure SQLite). | Small-to-moderate native binary (few MB to tens of MB); low idle RSS, bounded by RocksDB block cache if enabled. |
| [XTDB 1.x](https://xtdb.com/) | Clojure on JVM over RocksDB or LMDB (`xtdb-lmdb`) | Native bitemporal (`valid-time` and `tx-time` indexed automatically, `as-of` / `as-at`). | ❌<br/>Requires JVM (no official GraalVM `native-image` support due to dynamic runtime codegen and JNI KV bindings). | JVM heap plus `-XX:MaxDirectMemorySize` (LMDB) or RocksDB block cache; typically hundreds of MB RSS. |
| [XTDB 2.x](https://xtdb.com/) | Clojure + Kotlin on JVM over Apache Arrow columnar blocks | Native bitemporal (`valid-time` and `system-time` first-class across SQL/XTQL and immutable `.arrow` blocks). | ❌<br/>Requires JVM (no official GraalVM `native-image` support; relies on Arrow direct buffers and dynamic runtime). | JVM heap plus tiered `MemoryCache`/`DiskCache` buffer pool and Arrow direct memory; server-class hundreds of MB+ RSS. |
| [Dolt](https://www.dolthub.com/) | Go MySQL-compatible engine over Prolly Trees | Native commit-graph transaction time (`AS OF` commit/branch/timestamp, diff/merge).<br/>Valid-time requires schema columns for bitemporal modeling. | ✅<br/>Single Go binary or embedded Go driver (~30–50+ MB driver footprint; ~40–160+ MB binary). | Go runtime plus commit-graph caches; production guidance provisions ~10–20% of DB disk size in RAM and periodic `dolt gc`. |
| [TerminusDB](https://terminusdb.com/) | SWI-Prolog + Rust `terminus-store` delta layers | Native commit-graph transaction time (immutable delta layers, branch/diff/time-travel).<br/>Valid-time requires schema properties. | ❌<br/>Hybrid SWI-Prolog + Rust runtime rather than a minimal standalone embedded binary. | Moderate-to-heavy (SWI-Prolog clause indexes plus Rust layer caches). |

## Desired state

- `services.agentelegraph.plugins.storage` in `nix/modules/common-options.nix` builds on the shared foundation from [Plugin runtime and config](../../06%20Plugin%20runtime%20and%20config/_0-overview.md) for both `darwinModules` and `homeManagerModules`:
  - `plugins.storage.backend`: `types.nullOr types.str` selecting the active storage alias.
  - `plugins.storage.backends`: `types.attrsOf` submodule extending `mkExternalPluginSubmodule` with `kind` (`"sqlite"` or `"external"`) so external storage flake packages (such as `inputs.agentelegraph-datalevin.packages.${system}.default`) resolve via `lib.getExe` without manual `/nix/store` paths.
- Module assertions validate that `plugins.storage.backend` (if non-null) names a known alias (`"sqlite"` or a key in `plugins.storage.backends`), and `nix/checks/modules.nix` verifies both `home-manager-module-eval` and `darwin-module-eval` with an external storage plugin package configured.
- `README.md` includes a dedicated storage plugins section explaining:
  - How `plugins.storage` configures built-in SQLite and external storage plugins via sparse `$XDG_CONFIG_HOME/agentelegraph/config.yaml`.
  - A complete end-to-end GraalVM `native-image` Datalevin external repository example showing the `initialize` options map (`options: { db_path: "~/.local/share/agentelegraph/datalevin" }`), declarative Nix flake wiring into `services.agentelegraph.plugins.storage`, keeping external plugin `devShells.default` free of their own compiled package, using `nix-flake-bump-cascade` for recurring or multi-repo flake-input bumps, and running `agentelegraph plugin verify --domain storage` in `nix flake check`.
  - The storage backend capability and footprint summary so plugin authors choose an engine matching their temporal-history and resource requirements.
  - A summary linking `docs/host-architecture.md` with crisp guidance for both the Rust host and Clojure/Babashka rewrite paths.
- `docs/plugin-protocol.md` provides a minimal language-agnostic plugin skeleton checklist (stdio flushing, `stderr`-only logging, `initialize` `options` validation, atomic `drain_unread` and `claim_due_unread_alerts` for storage, and `SIGTERM` shutdown) plus JSON-RPC session transcript examples suitable for Clojure/GraalVM, Babashka, Rust, TypeScript, Go, or POSIX `sh` implementations.
- `docs/host-architecture.md` publishes the Rust-versus-Clojure (JVM), Clojure (GraalVM `native-image`), and Babashka comparison matrix, host-dependent assumptions, and dual-path recommendations recorded in [Plugin runtime and config/_1-decisions.md](../../06%20Plugin%20runtime%20and%20config/_1-decisions.md).

## Transition

- Add `services.agentelegraph.plugins.storage` options, alias assertions, and system-config YAML serialization to `nix/modules/common-options.nix` and extend `nix/checks/modules.nix` with dummy `pkgs.writeShellScriptBin` storage plugin tests across both Darwin and Home Manager evaluations.
- Create `docs/host-architecture.md` capturing the host comparison matrix and dual-path recommendations, and link it from `docs/plugin-protocol.md` and `README.md`.
- Update `README.md` with the `plugins.storage` configuration guide, GraalVM `native-image` Datalevin walkthrough (YAML config, Nix module snippet, and `agentelegraph plugin verify` flake check snippet), and storage backend comparison summary.
- Add the external plugin author checklist and minimal JSON-RPC session transcript examples to `docs/plugin-protocol.md`.
