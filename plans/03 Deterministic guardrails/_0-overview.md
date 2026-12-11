---
state: proposed
needs:
  - 02 DRY and crate adoption/goal
  - clippy-disallowed-and-dep-hygiene
  - proptest-differential-and-chunk-fuzz
  - insta-snapshots-and-nextest
observed-commit: b784864
---

# Deterministic guardrails

## Observed state

`Cargo.toml` enforces `#![forbid(unsafe_code)]` alongside `unwrap_used`, `expect_used`, `panic`, and `wildcard_enum_match_arm` Clippy denies, and `nix/checks/rust.nix` runs `craneLib.cargoClippy` and `craneLib.cargoTest`.
However, recurring architectural and correctness invariants are currently checked only by human review or scattered ad-hoc tests:

- No `clippy.toml` exists to mechanically forbid proxy-sensitive raw `reqwest::Client::new` / `reqwest::get` calls, blocking `std::thread::sleep` inside async modules, non-atomic `std::fs::write` on state or secret paths, or direct `std::time::SystemTime::now` calls outside `src/util/`.
- `nix/checks/` runs neither `cargo-machete` (unused dependency detection) nor `cargo-deny` (license, duplicate crate, and advisory hygiene).
- `proptest` is already in `[dev-dependencies]`, yet only a single FIFO test in `src/core/state.rs` uses it; no stateful differential harness checks `InMemoryStore` against `SqliteStore` across `register`, `send`, `wait`, `revoke`, `expire`, and `restart` sequences, and no arbitrary chunk-boundary property tests fuzz `AnsiStripper` or `ExitBannerWatcher`.
- Rendered Markdown cards, terminal box tables, `config/schema.yaml`, and the `<= 4,500 B` MCP tool catalog schema rely on brittle manual substring assertions instead of `insta` golden snapshots, and `flake.nix` `devshells.default` does not ship `cargo-nextest` for fast parallel inner-loop test execution.

## Non-goals

- Exhaustive state-space model checking (`stateright`), `crates/agentelegraph-core` Cargo workspace extraction, virtual-clock Deterministic Simulation Testing (DST), `cargo-mutants` mutation testing, and fixture-based skill/hook evals belong to [09 Long-tail verification and formal methods](../09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md) so they do not delay core feature plans.
- Introducing new broker features, MCP tool renames, or storage plugin wire contracts is out of scope; those belong to [04 Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) through [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- Replacing `craneLib.cargoTest` in `nix flake check` with `cargo-nextest` is optional; this plan places `cargo-nextest` in `devshells.default.packages` for rapid local inner loops without destabilizing sandboxed Nix checks.

## Rabbit holes

> [!WARNING]
> Keep every guardrail fast, deterministic, and offline-capable inside `nix flake check`; never add checks that require network access (such as live `cargo-audit` advisory fetches) or brittle timing sleeps.

- Do not add `clippy.toml` disallowed-method bans before [02 DRY and crate adoption](../02%20DRY%20and%20crate%20adoption/_0-overview.md) lands the canonical helpers (`util::fs::write_owner_only_atomic`, `BrokerClient`, `McpHttpClient`), or every call site will need throwaway `#[allow]` overrides.
- Do not couple `insta` snapshots to ephemeral timestamps, random UUIDs, or local host paths; redact dynamic fields with `insta` redactions so snapshots are 100% deterministic across machines.
- Do not let `proptest` differential cases grow slow in `cargo test`; keep default case counts tuned so the full suite runs in a few seconds while allowing `PROPTEST_CASES` overrides for deeper local runs.

## Architecture and domain split

This plan lands right after [02 DRY and crate adoption](../02%20DRY%20and%20crate%20adoption/_0-overview.md) to establish high-ROI deterministic guardrails that automatically protect [04 Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) through [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md):

- **Static:** `clippy.toml` (`disallowed-methods` and `disallowed-types`) enforcing canonical HTTP, filesystem, clock, and async-safety boundaries at compile time, plus `cargo-machete` and offline `cargo-deny` (`bans` + `licenses`) checks in `nix/checks/`.
- **Testing (property & fuzz):** stateful `proptest` differential harness verifying `InMemoryStore` and `SqliteStore` equivalence across randomized command sequences (structured for direct reuse by [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md)), plus arbitrary byte-chunk boundary property tests for `AnsiStripper` and `ExitBannerWatcher`.
- **Testing (snapshots & inner loop):** `insta` golden snapshots for rendered Markdown cards, terminal tables, `config/schema.yaml`, and the `<= 4,500 B` MCP tool catalog schema, plus `cargo-nextest` in `flake.nix` `devshells.default`.

```mermaid
flowchart LR
  dry["02 DRY and crate adoption"]
  static["Static (clippy.toml, machete, deny)"]
  prop["Testing (proptest differential and chunk fuzz)"]
  snap["Testing (insta snapshots and nextest)"]

  dry --> static
  dry --> prop
  dry --> snap
```

## Desired state

- `clippy.toml` enforces compile-time bans on raw `reqwest::Client::new` / `reqwest::get`, blocking `std::thread::sleep` in async modules, raw `std::fs::write` on state/secret paths, and direct `std::time::SystemTime::now` outside `src/util/` (with tightly scoped `#[allow(clippy::disallowed_methods)]` only inside the canonical wrapper implementations).
- `nix/checks/` runs `cargo-machete` and offline `cargo-deny` (`deny.toml` covering licenses and duplicate/banned crates) cleanly inside `nix flake check`.
- A reusable `proptest` stateful differential suite verifies step-by-step parity between `InMemoryStore` and `SqliteStore` across randomized `register`, `send`, `wait`, `revoke`, `expire`, and `restart` sequences, and chunk-boundary property tests verify `AnsiStripper` and `ExitBannerWatcher` invariance across arbitrary byte splits.
- `insta` golden snapshots lock rendered Markdown cards, terminal box tables, `config/schema.yaml`, and the `<= 4,500 B` MCP tool catalog schema against unintended regressions.
- `flake.nix` `devshells.default.packages` ships contributor tools (`pkgs.cargo-nextest`, `pkgs.cargo-machete`, `pkgs.cargo-deny`) while keeping `devShells.default` free of `self.packages` and `craneLib.devShell { checks = self.checks.${system}; }` so `direnv` and `nix develop` stay instant across source edits.

### Check

- `cargo clippy --all-targets --all-features -- -D warnings` enforces all `clippy.toml` `disallowed-methods` and `disallowed-types` rules with zero violations.
- `cargo test` (and `cargo nextest run` inside `nix develop`) passes the `proptest` differential store suite, `AnsiStripper` and `ExitBannerWatcher` chunk-boundary tests, and all `insta` snapshot tests cleanly.
- `nix flake check` passes `agentelegraph-clippy`, `agentelegraph-tests`, `cargo-machete`, and `cargo-deny` checks offline with zero warnings, and `nix-store --query --requisites "$(nix eval --raw .#devShells.<system>.default.drvPath)"` does not list the repository's own compiled package `.drv`.
