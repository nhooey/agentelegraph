---
state: implemented
needs:
  - 02 DRY and crate adoption/goal
  - clippy-disallowed-and-dep-hygiene
  - proptest-differential-and-chunk-fuzz
  - insta-golden-snapshots
  - fast-consolidated-test-suite
---

# Deterministic guardrails

## Observed state

`Cargo.toml` enforces `#![forbid(unsafe_code)]` alongside `unwrap_used`, `expect_used`, `panic`, and `wildcard_enum_match_arm` Clippy denies, `dev/checks/rust.nix` already runs `craneBuild.clippy` and `craneBuild.nextest` (`agentelegraph-tests`), `dev/flake-module.nix` already ships `pkgs.cargo-nextest` in `devshells.default` and `ast-grep` / `cargo-machete` / `cargo-modules` / `nix-tree` in `devshells.analysis`.
However, four deterministic guardrail and test-speed gaps remain:

- No `clippy.toml` exists to mechanically forbid proxy-sensitive raw `reqwest::Client::new` / `reqwest::get` calls, blocking `std::thread::sleep` inside async modules, non-atomic `std::fs::write` on state or secret paths, or direct `std::time::SystemTime::now` calls outside `src/util/`, and `dev/checks/rust.nix` does not yet run `cargo-machete` or offline `cargo-deny` (`deny.toml`).
- `proptest` is already in `[dev-dependencies]`, yet only a single FIFO test in `src/core/state.rs` uses it; no stateful randomized differential harness drives `InMemoryStore` against `SqliteStore` across randomized command and restart sequences (extending Plan `12`'s deterministic `src/storage/contract_tests.rs`), and no arbitrary chunk-boundary property tests fuzz `AnsiStripper` or `ExitBannerWatcher`.
- Rendered Markdown cards, terminal box tables, `config/schema.yaml`, and the `<= 4,500 B` MCP tool catalog schema rely on manual substring assertions rather than `insta` golden snapshots.
- Integration tests link eight separate binaries under `tests/`, duplicate some in-process scenarios and CLI parsing checks via subprocess spawns, wait on real wall-clock timers in unit tests, and open temp-file SQLite databases where `SqliteStore::open_in_memory()` suffices.

## Non-goals

- Exhaustive state-space model checking (`stateright`), `crates/agentelegraph-core` Cargo workspace extraction, virtual-clock Deterministic Simulation Testing (DST), `cargo-mutants` mutation testing, and fixture-based skill/hook evals belong to [09 Long-tail verification and formal methods](../09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md) so they do not delay core feature plans.
- Introducing broker features, MCP tool renames, or storage plugin wire contracts is out of scope; those belong to [12 Multi-bot reliability and observability](../12%20Multi-bot%20reliability%20and%20observability/_0-overview.md) and [04 Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) through [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md).

## Rabbit holes

> [!WARNING]
> Keep every guardrail fast, deterministic, and offline-capable inside `nix flake check`; never add checks that require network access (such as live `cargo-audit` advisory fetches) or brittle timing sleeps.

- Do not add `clippy.toml` disallowed-method bans before [02 DRY and crate adoption](../02%20DRY%20and%20crate%20adoption/_0-overview.md) lands the canonical helpers (`util::fs::write_owner_only_atomic`, `BrokerClient`, `McpHttpClient`), or every call site will need throwaway `#[allow]` overrides.
- Do not couple `insta` snapshots to ephemeral timestamps, random UUIDs, or local host paths; redact dynamic fields with `insta` redactions so snapshots stay 100% deterministic across machines.
- Do not let `proptest` differential cases grow slow in `cargo nextest run`; keep default case counts tuned so the full suite runs in a few seconds while allowing `PROPTEST_CASES` overrides for deeper local runs.

## Architecture and domain split

This plan lands right after [02 DRY and crate adoption](../02%20DRY%20and%20crate%20adoption/_0-overview.md) to establish high-ROI deterministic guardrails protecting core feature tracks:

- **Static:** `clippy.toml` (`disallowed-methods` and `disallowed-types`) enforcing canonical HTTP, filesystem, clock, and async-safety boundaries at compile time, plus `cargo-machete` and offline `cargo-deny` (`bans` + `licenses`) checks in `dev/checks/rust.nix` and `pkgs.cargo-deny` in `devshells.analysis`.
- **Testing (property & fuzz):** stateful `proptest` differential harness verifying `InMemoryStore` and `SqliteStore` equivalence across randomized command sequences (extending Plan `12`'s `src/storage/contract_tests.rs`, folding duplicated per-backend scenario tests out of `src/storage/sqlite/tests.rs`, and structured for direct reuse by [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md)), plus arbitrary byte-chunk boundary property tests for `AnsiStripper` and `ExitBannerWatcher`.
- **Testing (snapshots):** a Display IR with three minimal `insta` golden snapshots (plus two `proptest` layout invariants) replacing brittle line-by-line assertions in `src/core/display/tests.rs` and locking the `<= 4,500 B` MCP tool catalog schema (`mcp_tool_catalog.snap`), with `.snap` files exposed in `nix/crane.nix`.
- **Testing (consolidated & fast suite):** single `tests/integration.rs` integration binary, pruned duplicate in-process and subprocess CLI tests, `tokio::time::pause()` + `advance()` virtual-time unit tests (`cargo test --lib` under `0.5 s`), `SqliteStore::open_in_memory()` for non-reopen tests, and unoptimized test compilation in `nix/crane.nix` / `dev/checks/rust.nix`.

```mermaid
flowchart LR
  dry["02 DRY and crate adoption"]
  static["Static (clippy.toml, machete, deny)"]
  prop["Testing (proptest differential and chunk fuzz)"]
  snap["Testing (insta golden snapshots)"]
  fast["Testing (fast consolidated suite and virtual time)"]

  dry --> static
  dry --> prop
  dry --> snap
  dry --> fast
  prop --> fast
  snap --> fast
```

## Desired state

- `clippy.toml` enforces compile-time bans on raw `reqwest::Client::new` / `reqwest::get`, blocking `std::thread::sleep` in async modules, raw `std::fs::write` on state/secret paths, and direct `std::time::SystemTime::now` outside `src/util/` (with tightly scoped `#[allow(clippy::disallowed_methods)]` only inside the canonical wrapper implementations).
- `dev/checks/rust.nix` runs `cargo-machete` and offline `cargo-deny` (`deny.toml` covering licenses and duplicate/banned crates) cleanly inside `nix flake check`, and `devshells.analysis` (`dev/flake-module.nix`) ships `pkgs.cargo-deny` alongside `pkgs.cargo-machete` while keeping `devshells.default` lean and free of `self.packages`.
- A reusable `proptest` stateful differential suite verifies step-by-step parity between `InMemoryStore` and `SqliteStore` across randomized command and restart sequences (with duplicated per-backend scenario tests removed from `src/storage/sqlite/tests.rs`), and chunk-boundary property tests verify `AnsiStripper` and `ExitBannerWatcher` invariance across arbitrary byte splits.
- Display IR plus three minimal `insta` golden snapshots (with two `proptest` layout invariants in `src/core/display/tests.rs`) and `mcp_tool_catalog.snap` lock rendered Markdown cards, terminal box tables, and the `<= 4,500 B` MCP tool catalog schema against unintended regressions.
- All integration tests link as one `tests/integration.rs` binary with pruned duplicate scenarios and subprocess CLI tests, async unit tests use `tokio::time::pause()` and `advance()` so `cargo test --lib` completes in `< 0.5 s`, and non-reopen SQLite tests use `SqliteStore::open_in_memory()`.
- `nix/crane.nix` and `dev/checks/rust.nix` run unoptimized `craneBuild.nextest` `agentelegraph-tests` cleanly offline.

### Check

- `cargo clippy --workspace --all-targets -- -D warnings` enforces all `clippy.toml` `disallowed-methods` and `disallowed-types` rules with zero violations.
- `cargo test --lib` completes in `< 0.5 s`, and `cargo nextest run --workspace` passes the consolidated `tests/integration.rs` binary, `proptest` differential store suite, chunk-boundary tests, and all `insta` snapshot tests cleanly.
- `nix flake check` passes `agentelegraph-clippy`, unoptimized `agentelegraph-tests`, `agentelegraph-machete`, and `agentelegraph-deny` checks offline with zero warnings, and `devshells.default` excludes the repository's own compiled package `.drv`.
