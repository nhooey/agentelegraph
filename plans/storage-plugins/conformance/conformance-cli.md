---
state: proposed
needs:
  - shared-conformance-suite
  - broker-backend-selection
touches:
  - src/cli/mod.rs
  - src/cli/storage_conformance.rs
  - src/storage/conformance.rs
observed-commit: f78fe5c
---

# External plugin conformance CLI

## Observed state

`src/cli/mod.rs` provides subcommands for `serve`, `status`, `sessions`, `cancel-waiter`, `config`, `hook`, `setup`, `launch`, `preview`, and `session-title`, with no subcommand to validate an external storage plugin binary.
External plugin authors have no standalone `agentelegraph` command to run against their binary in local tests or `nix flake check`.

## Desired state

- `agentelegraph storage-conformance` runs the black-box conformance suite from `src/storage/conformance.rs` against any external storage plugin command (`agentelegraph storage-conformance [OPTIONS] <COMMAND> [-- <ARGS>...]`).
- CLI flags follow `agentelegraph` conventions and `config` options:
  - `--options-json <JSON>` or `--options-yaml <YAML>`: opaque backend options object passed in `hello` (supports a `{db_dir}` placeholder or `--persistent-dir <PATH>` helper so restart durability tests receive an isolated temporary directory cleanly).
  - `--timeout-ms <MS>`: per-request RPC timeout override (default `5000`).
  - `--env <KEY=VALUE>`: repeatable environment variable override for the spawned plugin process.
  - `--json`: machine-readable report listing each check name, pass/fail status, duration, and failure diagnostic.
- When `agentelegraph storage-conformance` detects the `"revoke_message"` capability in `hello`, it runs the revocation conformance checks automatically and records any skipped optional checks explicitly in output.
- Exit status is `0` when all applicable checks pass and non-zero when startup, `hello`, any contract assertion, or clean shutdown fails.
- External repositories (such as a GraalVM `native-image` Datalevin plugin flake) and alternative host implementations (such as a JVM Clojure or Babashka broker) can invoke `agentelegraph storage-conformance` directly in tests or `nix flake check` with zero network access and isolated temporary directories.

## Transition

- Add `Command::StorageConformance` with `StorageConformanceArgs` (`command`, `args`, `--options-json`, `--options-yaml`, `--persistent-dir`, `--timeout-ms`, `--env`, `--json`) to `src/cli/mod.rs`.
- Connect `src/cli/storage_conformance.rs` to the runner in `src/storage/conformance.rs`, printing a progressive human summary (totals, failures, skipped optional checks) or structured JSON under `--json`.
- Add CLI argument parsing tests in `src/cli/mod.rs` and end-to-end CLI execution tests covering both passing and intentionally failing mock plugin scripts.
