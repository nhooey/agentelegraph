---
state: proposed
needs:
  - core-workspace-boundary
  - stateright-protocol-models
  - deterministic-simulation-testing
  - mutation-testing-and-skill-evals
observed-commit: 9c9f6b6
---

# Long-tail verification and formal methods

## Observed state

After [03 Deterministic guardrails](../03%20Deterministic%20guardrails/_0-overview.md) and core product features ([04 Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) through [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md) and [12 Multi-bot reliability and observability](../12%20Multi-bot%20reliability%20and%20observability/_0-overview.md)) land, several deeper verification and structural isolation techniques remain unimplemented:

- `Cargo.toml` is already a Cargo workspace (`members = [".", "workarounds/harness/antigravity"]`, `resolver = "3"`, `[workspace.lints]`), yet pure domain logic (`src/core/`) still lives inside the root `agentelegraph` crate alongside `tokio`, `axum`, `rusqlite`, and `reqwest`, so only code review prevents accidental I/O imports inside core state machines and query ADTs.
- Concurrency protocols (`WakeupHub` + `wait`/`send` + `broker_restarting` + `DELETE /mcp`, at-most-once unread alert sweeps, `Mcp-Session-Id` restart recovery, and Plan `12` ack-lease expiry) are verified by example and property tests rather than exhaustive state-space model checking.
- Multi-hour multi-agent broker traffic, TTL expiries, unread-alert sweeps, and restart interleavings are not simulated under a seeded virtual clock (`tokio::time::pause()`) with deterministic seed replay (reusing Plan `12`'s injectable `Clock` seam on `BrokerService` when landed).
- Test-suite fault-detection strength on `src/broker/` and `src/launch/exit_banner.rs` is not measured with mutation testing (`cargo-mutants`), and `skills/agentelegraph/SKILL.md` plus harness hooks lack an automated fixture-based eval suite.

## Non-goals

- Fast, high-ROI static bans (`clippy.toml`), dependency hygiene (`cargo-machete`, `cargo-deny`), `proptest` store differential tests, chunk-boundary fuzzing, `insta` golden snapshots, and consolidated fast test targets belong to [03 Deterministic guardrails](../03%20Deterministic%20guardrails/_0-overview.md) (with `cargo-nextest` already wired in `nix/crane.nix` and `dev/checks/rust.nix`).
- Core user-facing features (uniform query, unread timeout alerts, plugin runtime, multiplexer plugins, storage plugins, and multi-bot reliability) belong to plans [04](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) through [08](../08%20Storage%20plugins/_0-overview.md) and [12](../12%20Multi-bot%20reliability%20and%20observability/_0-overview.md); this plan is placed intentionally last so none of its leaves block product delivery.
- External model-checking toolchains requiring JVM or Python runtimes (such as TLA+ / TLC or Alloy) are excluded in favor of pure-Rust `stateright` models that execute directly via `cargo test`.
- Heavyweight mutation runs or LLM-backed evals must never slow down or introduce flakiness into `nix flake check`; they run as opt-in checks or dedicated local/CI apps.

## Rabbit holes

> [!WARNING]
> Treat the leaves in this plan as independent, pick-and-choose investments; do not turn them into a monolithic prerequisite before shipping core features or let model state spaces explode past a few seconds per test.

- Do not extract `crates/agentelegraph-core` into the Cargo workspace before [04 Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) stabilizes the `Query` ADT and domain model, or workspace moves will cause unnecessary churn.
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
  guardrails["03 Deterministic guardrails"]
  query["04 Uniform query and outbound status"]
  alerts["05 Unread timeout alerts"]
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
