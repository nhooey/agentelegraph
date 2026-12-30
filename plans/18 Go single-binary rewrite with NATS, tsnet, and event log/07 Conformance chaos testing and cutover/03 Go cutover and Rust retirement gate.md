---
state: implemented
needs:
  - 19 bbolt storage and tiered archive/rapid-differential-crash-and-compaction-suite
  - live-mux-agent-and-nspawn-chaos-integration-parity
---

# Go cutover and Rust retirement gate

## Desired state

- Operators have reviewed side-by-side dual-binary conformance results, `pgregory.net/rapid` differential storage parity runs, Go vs. Rust binary-size measurements (default `ts_omit_*` build and `-tags notsnet` slim build), `< 10 ms` p95 hook cold-start benchmarks, CloudEvents 1.0 schema/redaction/replay and daemon secret-canary results, and the green 6-scenario OrbStack `aarch64-linux` `federation-nspawn-go` run.
- Operators have verified a live rollout dry run on a Rust-created `broker.sqlite3` database and confirmed that retiring `Cargo.toml`, `src/`, and `nix/crane.nix` is authorized.

### Check

- Zero unexplained behavioral or wire-format regressions remain between `packages.<system>.agentelegraph` and `packages.<system>.agentelegraph-go`.
- Explicit human approval is recorded before marking this gate `implemented` and unblocking `flip-default-package-and-retire-rust-toolchain`.
