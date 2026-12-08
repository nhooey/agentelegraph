---
state: proposed
needs:
  - shared-conformance-suite
  - broker-backend-selection
  - bundled-cmux-and-tmux-plugins
touches:
  - src/cli/mod.rs
  - src/cli/plugin.rs
  - src/plugins/conformance.rs
observed-commit: a92ea30
---

# Unified plugin verification CLI

## Observed state

`src/cli/mod.rs` provides subcommands for `serve`, `status`, `sessions`, `cancel-waiter`, `config`, `hook`, `setup`, `launch`, `preview`, and `session-title`, with no subcommand to validate an external plugin binary.
External storage and multiplexer plugin authors have no standalone `agentelegraph` command to run against their binary in local tests or `nix flake check`.

## Desired state

- `agentelegraph plugin verify` runs the black-box conformance suite from `src/plugins/conformance.rs` against any external plugin command (`agentelegraph plugin verify [OPTIONS] <COMMAND> [-- <ARGS>...]`).
- CLI flags follow `agentelegraph` conventions:
  - `--domain <auto|storage|multiplexer>`: restricts verification to one capability domain or auto-detects every domain advertised in `initialize` (default `auto`).
  - `--options-json <JSON>` or `--options-yaml <YAML>`: opaque plugin options object passed in `initialize` (supports a `{db_dir}` placeholder or `--persistent-dir <PATH>` helper so storage restart durability tests receive an isolated temporary directory cleanly).
  - `--timeout-ms <MS>`: per-request RPC timeout override (default `5000`).
  - `--env <KEY=VALUE>`: repeatable environment variable override for the spawned plugin process.
  - `--json`: machine-readable report listing plugin identity, negotiated capabilities, each check name, pass/fail/skip status, duration, and failure diagnostic.
- When `agentelegraph plugin verify` detects optional capabilities in `initialize` (such as `capabilities.storage.revoke_message`, `capabilities.multiplexer.notify`, or `capabilities.multiplexer.status_badge`), it runs those checks automatically and records any skipped optional checks explicitly in output.
- Exit status is `0` when all applicable checks pass and non-zero when startup, `initialize`, any contract assertion, or clean shutdown fails.
- External repositories (such as a GraalVM `native-image` Datalevin storage plugin flake or a Zellij/WezTerm multiplexer plugin flake) and alternative host implementations (such as a JVM Clojure or Babashka broker) can invoke `agentelegraph plugin verify` directly in tests or `nix flake check` with zero network access and isolated temporary directories.

## Transition

- Add `Command::Plugin` with `PluginSubcommand::Verify(PluginVerifyArgs)` (`--domain`, `command`, `args`, `--options-json`, `--options-yaml`, `--persistent-dir`, `--timeout-ms`, `--env`, `--json`) to `src/cli/mod.rs`.
- Create `src/cli/plugin.rs` connecting to `src/plugins/conformance.rs`, printing a progressive human summary (totals, failures, skipped optional checks) or structured JSON under `--json`.
- Add CLI argument parsing tests in `src/cli/mod.rs` and end-to-end CLI execution tests covering passing and intentionally failing mock storage and multiplexer plugin scripts.
