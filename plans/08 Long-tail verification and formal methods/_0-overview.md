---
state: proposed
needs:
  - core-workspace-boundary
  - stateright-protocol-models
  - deterministic-simulation-testing
  - mutation-testing-and-skill-evals
observed-commit: 61fc760
---

# Long-tail verification and formal methods

## Observed state

After [02 Deterministic guardrails](../02%20Deterministic%20guardrails/_0-overview.md) and core product features ([03 Uniform query and outbound status](../03%20Uniform%20query%20and%20outbound%20status/_0-overview.md) through [07 Storage plugins](../07%20Storage%20plugins/_0-overview.md)) land, several deeper verification and structural isolation techniques remain unimplemented:

- Pure domain logic (`src/core/`) lives inside the same single Cargo crate as `tokio`, `axum`, `rusqlite`, and `reqwest`, so only code review prevents accidental I/O imports inside core state machines and query ADTs.
- Concurrency protocols (`WakeupHub` + `wait`/`send` + `broker_restarting` + `DELETE /mcp`, at-most-once unread alert sweeps, and `Mcp-Session-Id` restart recovery) are verified by example and property tests rather than exhaustive state-space model checking.
- Multi-hour multi-agent broker traffic, TTL expiries, unread-alert sweeps, and restart interleavings are not simulated under a seeded virtual clock (`tokio::time::pause()`) with deterministic seed replay.
- Test-suite fault-detection strength on `src/broker/` and `src/launch/exit_banner.rs` is not measured with mutation testing (`cargo-mutants`), and `skills/agentelegraph/SKILL.md` plus harness hooks lack an automated fixture-based eval suite.

## Non-goals

- Fast, high-ROI static bans (`clippy.toml`), dependency hygiene (`cargo-machete`, `cargo-deny`), `proptest` store differential tests, chunk-boundary fuzzing, `insta` golden snapshots, and `cargo-nextest` belong to [02 Deterministic guardrails](../02%20Deterministic%20guardrails/_0-overview.md).
- Core user-facing features (uniform query, unread timeout alerts, plugin runtime, multiplexer plugins, and storage plugins) belong to plans [03](../03%20Uniform%20query%20and%20outbound%20status/_0-overview.md) through [07](../07%20Storage%20plugins/_0-overview.md); this plan is placed intentionally last so none of its leaves block product delivery.
- External model-checking toolchains requiring JVM or Python runtimes (such as TLA+ / TLC or Alloy) are excluded in favor of pure-Rust `stateright` models that execute directly via `cargo test`.
- Heavyweight mutation runs or LLM-backed evals must never slow down or introduce flakiness into `nix flake check`; they run as opt-in checks or dedicated local/CI apps.

## Rabbit holes

> [!WARNING]
> Treat the four leaves in this plan as independent, pick-and-choose investments; do not turn them into a monolithic prerequisite before shipping core features or let model state spaces explode past a few seconds per test.

- Do not split `Cargo.toml` into a multi-crate workspace (`crates/agentelegraph-core`) before [03 Uniform query and outbound status](../03%20Uniform%20query%20and%20outbound%20status/_0-overview.md) stabilizes the `Query` ADT and domain model, or workspace moves will cause unnecessary churn.
- Do not let `stateright` models mirror every field of `BrokerService`; abstract only the concurrency-critical state variables so exhaustive BFS completes in seconds.
- Do not write wall-clock sleeps into DST or eval fixtures; use `tokio::time::pause()` and deterministic RNG seeds so every failing seed replays identically.

## Architecture and domain split

Each leaf in this plan is independent and can be adopted on its own once its specific upstream prerequisite lands:

- **Architecture:** extract pure-`std` domain types, `Query` ADTs, and state machines into `crates/agentelegraph-core` so I/O crates (`tokio`, `rusqlite`, `reqwest`) are unimportable from core logic at compile time.
- **Formal:** embedded pure-Rust `stateright` model checks in `cargo test` proving wakeup/deadlock freedom, unread-alert at-most-once and anti-loop invariants, and `Mcp-Session-Id` restart/delete safety.
- **Runtime:** seeded virtual-clock (`tokio::time::pause()`) Deterministic Simulation Testing over `BrokerService` + `InMemoryStore` running multi-hour traffic, expiries, sweeps, and restarts in `< 1 s`.
- **Testing:** targeted `cargo-mutants` checks on `src/broker/` and `src/launch/exit_banner.rs`, plus an automated fixture-based eval suite validating `skills/agentelegraph/SKILL.md` and harness hooks.

```mermaid
flowchart LR
  guardrails["02 Deterministic guardrails"]
  query["03 Uniform query and outbound status"]
  alerts["04 Unread timeout alerts"]
  core["Architecture (crates/agentelegraph-core)"]
  stateright["Formal (stateright protocol models)"]
  dst["Runtime (virtual-clock DST)"]
  mutants["Testing (cargo-mutants and skill evals)"]

  query --> core
  alerts --> stateright
  guardrails --> dst
  alerts --> dst
  guardrails --> mutants
```

## Desired state

- Pure-`std` domain types, `Query` ADTs, and core state machines live in `crates/agentelegraph-core` with zero I/O dependencies (`tokio`, `rusqlite`, `reqwest`), enforced by Cargo's dependency graph at compile time.
- Embedded `stateright` model checks run under `cargo test` and exhaustively verify wakeup/restart liveness, unread-alert at-most-once / anti-loop safety, and `Mcp-Session-Id` persistence/reconnect/`DELETE /mcp` safety.
- A seeded virtual-clock DST harness exercises `BrokerService` + `InMemoryStore` across simulated multi-hour workloads, TTL expiries, unread-alert sweeps, and restarts in `< 1 s` with deterministic seed replay and continuous runtime invariant checks.
- Targeted `cargo-mutants` runs verify test strength on `src/broker/` and `src/launch/exit_banner.rs`, and a fixture-based eval suite empirically validates `skills/agentelegraph/SKILL.md` and harness hooks so mechanical rules graduate into deterministic checks.

### Check

- `cargo tree -p agentelegraph-core` shows zero `tokio`, `axum`, `rusqlite`, or `reqwest` dependencies.
- `cargo test` passes all `stateright` protocol model checks and seeded virtual-clock DST simulations in `< 5 s` total.
- Targeted `cargo mutants` runs on `src/broker/` and `src/launch/exit_banner.rs` achieve high mutant kill rates with any surviving mutants documented or closed, and the fixture-based skill/hook eval suite passes cleanly.
