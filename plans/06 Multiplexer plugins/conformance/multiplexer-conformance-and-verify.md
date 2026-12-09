---
state: proposed
needs:
  - bundled-cmux-and-tmux-plugins
touches:
  - src/plugins/conformance.rs
  - src/plugins/mod.rs
  - src/cli/mod.rs
  - src/cli/plugin.rs
  - tests/plugin_conformance.rs
observed-commit: b784864
---

# Multiplexer conformance suite and plugin verify CLI

## Observed state

Multiplexer tests live inside `src/launch/mux_title.rs` and `tests/fixtures/mux/`, and `src/cli/mod.rs` provides no `plugin verify` subcommand to validate an external multiplexer plugin executable.
External multiplexer plugin authors have no standalone `agentelegraph` command to run black-box contract checks against their binary in local tests or `nix flake check`.

## Desired state

- `src/plugins/conformance.rs` establishes the reusable, host-language-agnostic black-box plugin conformance runner with structured per-check pass/fail/skip reporting:
  - **Core protocol checks (all plugins):** `initialize` handshake negotiation, capability advertisement, rejection of incompatible `protocol_version` or invalid `options`, `stderr`-only logging (zero non-JSON noise on `stdout`), and clean `shutdown` / EOF exit.
  - **Multiplexer capability checks:** `multiplexer/detect` schema conformance under both matching and non-matching environments (returning `matched: false` cleanly without crashing when mux env vars are absent), `multiplexer/set_title` idempotency, blank-title handling, control-character sanitization, workspace-scope opt-in safety (`sync_workspace: false` never renames a workspace), capability-gated checks for `multiplexer/notify` and `multiplexer/status_badge` when advertised, and one-shot lifecycle compliance (exiting `0` cleanly after `stdin` closes within the timeout budget).
- `agentelegraph plugin verify [OPTIONS] <COMMAND> [-- <ARGS>...]` (`src/cli/plugin.rs`, wired into `src/cli/mod.rs`) exposes:
  - `--domain <auto|storage|multiplexer>`: restricts verification to one capability domain or auto-detects every domain advertised in `initialize` (default `auto`).
  - `--options-json <JSON>` or `--options-yaml <YAML>`: opaque plugin options object passed in `initialize`.
  - `--timeout-ms <MS>`: per-request RPC timeout override.
  - `--env <KEY=VALUE>`: repeatable environment variable override for the spawned plugin process.
  - `--json`: machine-readable report listing plugin identity, negotiated capabilities, each check name, pass/fail/skip status, duration, and failure diagnostic.
- Exit status is `0` when all applicable checks pass and non-zero when startup, `initialize`, any contract assertion, or clean shutdown fails.
- `tests/plugin_conformance.rs` executes the suite in `cargo test` against the bundled `cmux` and `tmux` multiplexer plugins (under fake fixtures) and intentionally failing mock plugins.

## Transition

- Create `src/plugins/conformance.rs` implementing the shared black-box conformance runner (core protocol checks plus multiplexer capability checks) and export `pub mod conformance;` from `src/plugins/mod.rs`.
- Add `Command::Plugin` with `PluginSubcommand::Verify(PluginVerifyArgs)` to `src/cli/mod.rs` and implement `src/cli/plugin.rs` printing progressive human summaries or `--json` reports.
- Create `tests/plugin_conformance.rs` running conformance and CLI verification tests against bundled `cmux`/`tmux` fixtures and mock multiplexer scripts.
