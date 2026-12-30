---
state: implemented
needs:
  - dual-binary-black-box-wire-conformance-suite
  - live-mux-agent-and-nspawn-chaos-integration-parity
  - go-cutover-and-rust-retirement-gate
  - flip-default-package-and-retire-rust-toolchain
---

# Conformance chaos testing and cutover

Validate the Go binary end to end against the Rust oracle across black-box HTTP/MCP/CLI/SQLite conformance tests, live `tmux`/agent harnesses, and the six-scenario OrbStack `aarch64-linux` `systemd-nspawn` chaos suite, then pass an explicit human cutover gate before flipping default Nix packages and retiring Rust.

## Desired state

- A black-box conformance suite (`tests/conformance/`) runs identically against both Rust (`packages.<system>.agentelegraph`) and Go (`packages.<system>.agentelegraph-go`), verifying wire, MCP catalog, Display IR, policy, hook latency, and Rust→Go SQLite upgrade parity.
- `nix/modules/{common-options,nixos,darwin,home-manager}.nix` expose structured `federation.nats`, `tailscale`, and `eventLog` options (zero secrets in `/nix/store`, full systemd hardening preserved), and `legacyPackages.<linux-system>.tests.federation-nspawn-go` passes all six OrbStack `aarch64-linux` `systemd-nspawn` fault-injection scenarios completely offline alongside `mux-integration-test` and `integration-test`.
- After human sign-off on `go-cutover-and-rust-retirement-gate`, Go becomes `packages.<system>.agentelegraph` / `default`, auxiliary test binaries port to Go `cmd/`, and Rust `Cargo.toml`/`src/`/`nix/crane.nix` are retired cleanly.

### Check

- Dual-binary conformance passes with zero unexplained divergences on both Rust and Go binaries.
- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn-go`, `nix run .#mux-integration-test`, and `nix flake check` pass cleanly before `go-cutover-and-rust-retirement-gate` is marked `implemented`.
- Post-cutover `nix flake check` and `legacyPackages.<linux-system>.tests.federation-nspawn` pass with zero Rust toolchain dependencies.

## Scope boundaries

### Non-Goals

- Adding post-parity features (such as `to_filter` cross-node gossip or external plugin runtimes) during the cutover window.

## Leaf split

- `01 Dual-binary black-box wire conformance suite.md`: black-box HTTP/MCP/CLI/SQLite parity oracle runnable against both Rust and Go binaries.
- `02 Live mux agent and nspawn chaos integration parity.md`: Nix module options (`federation.nats`, `tailscale`, `eventLog`), transport-decoupled 6-scenario `systemd-nspawn` chaos run (`federation-nspawn-go`), and live `mux-integration-test`/`integration-test` verification.
- `03 Go cutover and Rust retirement gate.md`: explicit human sign-off gate verifying parity evidence, binary sizes, `< 10 ms` hook latency, and chaos results before deleting Rust.
- `04 Flip default package and retire Rust toolchain.md`: promote Go to default package, port auxiliary test drivers (`mux-e2e`, `live-test`, `check-agy-workarounds`) to Go, and remove `Cargo.toml`/`src/`/`nix/crane.nix`.
