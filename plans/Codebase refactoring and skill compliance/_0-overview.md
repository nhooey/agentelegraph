---
state: proposed
needs:
  - unicode-width-and-ansi-consolidation
  - remove-hardcoded-display-defaults
  - broker-and-core-state-machines
  - opencode-and-canary-state-machines
  - rust-error-and-async-compliance
  - fixtures-shell-and-flake-hygiene
observed-commit: 3f9764e
---

# Codebase refactoring and skill compliance

## Observed state

A repository-wide architecture and skill compliance audit identified six independent areas of structural debt across the Rust broker, display renderer, TypeScript OpenCode plugin, canary runner, test fixtures, shell scripts, and Nix flakes.
Display width calculation relies on a hand-rolled codepoint threshold that misaligns CJK characters, combining marks, and BMP emoji, while three separate ANSI strippers exist across the codebase.
`impl Default for DisplayFormat` in `src/core/display.rs` duplicates shipped defaults from `config/defaults.yaml` (violating the `design-hygiene` shipped-defaults invariant), and `src/core/display.rs` has grown to 2,484 lines with three `#[allow(clippy::too_many_arguments)]` functions and imperative builder loops.
Broker wait authentication, session registration reclamation, message delivery state, the OpenCode background listener, and the `check_agy_workarounds` exit-hang probe encode state transitions via implicit mutable flags or nullable column combinations rather than exhaustive algebraic data types.
Several error-handling, async I/O, shell-hygiene, test-sleep, and Nix flake conventions have concrete drift across `src/setup/mod.rs`, `src/protocol/http.rs`, `src/bin/live_agents_test.rs`, `src/cli/hook.rs`, `src/broker/mod.rs`, `tests/launch_cli.rs`, `tools/agentelegraph-mux-e2e`, `tools/lib/state.sh`, `flake.nix`, and `skills-devshell/flake.nix`.

## Non-goals

- Preparatory seams specifically targeting "Launch UX and startup improvements" (`EnvValueKind`, nested `config show`, shared XDG helpers, `LaunchInputs`, and `src/launch/pty.rs` state machines) belong to [Preparatory refactoring before launch UX](../Preparatory%20refactoring%20before%20launch%20UX/README.md).
- Replacing battle-tested, tiny hand-rolled utilities that fail the library-adoption bar (glob matching in `src/core/filter.rs`, UTC/humantime formatting in `src/core/display.rs`, constant-time secret comparison in `src/core/model.rs`, YAML layering and Levenshtein in `src/config/mod.rs`, POSIX quoting in `src/util/mod.rs`, and raw `schema_migrations` vs. `rusqlite_migration` in `src/storage/sqlite.rs`) is out of scope.
- Changing wire formats, SQLite schema compatibility for existing user databases, or MCP tool signatures is out of scope.

## Rabbit holes

- Do not replace the SGR-preserving terminal card wrapper in `src/core/display.rs` with a generic ANSI stripping crate that discards styling state; only the plain ANSI stripping parser should be consolidated.
- Do not rewrite `schema_migrations` table semantics in `src/storage/sqlite.rs` or adopt `rusqlite_migration` in a way that breaks upgrades from existing user databases; keep the existing `schema_migrations` schema and migrate only the imperative `if current_version < N` ladder to a declarative `MIGRATIONS` slice.
- Do not blindly wrap every `BrokerService` SQLite query in `spawn_blocking` without first completing the "Design It Twice" trade-off evaluation against a dedicated SQLite actor thread and documented loopback acceptance.

## Desired state

- Terminal width measurement uses `unicode-width`, plain ANSI stripping uses one shared parser across `src/core/display.rs`, `src/launch/exit_banner.rs`, and `src/bin/check_agy_workarounds.rs`, and the deliberate hand-rolled library audit verdicts are recorded.
- `DisplayFormat` has no `Default` implementation duplicating `config/defaults.yaml`, production call sites thread `DisplayFormat` explicitly from `EffectiveConfig`, and `src/core/display.rs` is decomposed into focused submodules with typed parameter structs and functional iterators.
- Broker wait auth, session registration decisions, message delivery status, the OpenCode MCP listener, and the `check_agy_workarounds` exit-hang probe use explicit exhaustive state machines (with `proptest` sequence oracles for Rust core/broker transitions), `send_filtered_message` takes a typed `SendFilteredRequest`, and SQLite migrations run from a declarative `const MIGRATIONS` table.
- All `rust-error-handling` and `rust-async-review` findings in `src/setup/mod.rs`, `src/protocol/http.rs`, `src/bin/live_agents_test.rs`, `src/cli/hook.rs`, and `src/broker/mod.rs` are resolved or explicitly documented via "Design It Twice".
- Inline shell scripts in `tests/launch_cli.rs` live in `tests/fixtures/` under `shellcheck`, `tools/agentelegraph-mux-e2e` uses GNU `realpath`, `flake.nix` and `skills-devshell/flake.nix` follow `nix-flakes` ordering and drop unused `nix-skills`, shell scripts and Nix checks use long flags, `tools/lib/state.sh` is split into focused modules, and brittle wall-clock sleeps in Rust tests are replaced where deterministic polling or notification applies.

### Check

- `cargo test` passes all unit, integration, and `proptest` suites cleanly.
- `cargo clippy --all-targets -- --deny warnings` passes cleanly.
- `nix fmt` and `nix flake check` pass all Rust, `shellcheck`, formatting, and Nix module evaluation checks.
