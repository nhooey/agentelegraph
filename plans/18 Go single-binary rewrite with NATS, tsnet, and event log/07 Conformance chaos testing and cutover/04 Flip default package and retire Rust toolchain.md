---
state: implemented
needs:
  - go-cutover-and-rust-retirement-gate
touches:
  - flake.nix
  - dev/flake-module.nix
  - dev/checks/default.nix
  - dev/checks/rust.nix
  - dev/checks/go.nix
  - dev/tests/federation-nspawn.nix
  - nix/crane.nix
  - nix/go.nix
  - nix/modules/common-options.nix
  - nix/nspawn/federation-nodes.nix
  - tests/nspawn/federation_chaos.py
  - config/defaults.yaml
  - config/schema.yaml
  - config/go-extensions.yaml
  - config/go-extensions.schema.yaml
  - assets.go
  - internal/config/
  - cmd/
  - Cargo.toml
  - Cargo.lock
  - src/
  - workarounds/
  - AGENTS.md
  - docs/
observed-commit: a30e16b
---

# Flip default package and retire Rust toolchain

## Observed state

`flake.nix` builds `packages.<system>.agentelegraph` and `default`, `agentelegraph-mux-e2e`, `agentelegraph-live-test`, and `check-agy-workarounds` via `nix/crane.nix` from `Cargo.toml`, `src/`, and `workarounds/`, while `dev/flake-module.nix` includes Rust toolchains and `dev/checks/rust.nix`.

## Desired state

- `packages.<system>.agentelegraph` and `packages.<system>.default` build the single `CGO_ENABLED=0` Go binary via `nix/go.nix` (with `packages.<system>.agentelegraph-slim` exposed for `-tags notsnet`), and all four harness plugins (`claudePlugin`, `antigravityPlugin`, `codexPlugin`, `openCodePlugin`) point directly at the Go binary.
- Auxiliary verification binaries (`cmd/agentelegraph-mux-e2e`, `cmd/agentelegraph-live-test`, `cmd/check-agy-workarounds`) run in Go with identical CLI flags, dry-run JSON contracts (`dev/checks/shell.nix`), and 3-state canary exit codes (`0`/`1`/`2`).
- `config/go-extensions.{yaml,schema.yaml}` fold cleanly into `config/{defaults,schema}.yaml` (deleting the temporary coexistence overlay files), inert Plan 17 HTTP-outbox tuning keys (`max_concurrent_peers`, `request_timeout_ms`, `initial_backoff_ms`, `max_backoff_ms`, `relay_pull_interval_seconds`) and the legacy `"http"` transport branch in `tests/nspawn/federation_chaos.py` are removed cleanly, and `Cargo.toml`, `Cargo.lock`, `src/`, `workarounds/`, `nix/crane.nix`, `dev/checks/rust.nix`, and `crane` flake inputs are deleted while `legacyPackages.<linux-system>.tests.federation-nspawn` targets the default Go binary and `AGENTS.md` plus `docs/` reflect the Go-only architecture and check commands.

### Check

- `nix flake check` passes cleanly across Darwin and Linux with zero Rust toolchain inputs, validating Go unit/property/conformance tests, `golangci-lint`, `govulncheck`, `plugin-proxy-wiring`, `harness-permissions`, `dev/checks/modules.nix`, and `dev/checks/shell.nix`.
- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn --no-link --print-build-logs` and `nix run .#mux-integration-test` pass cleanly against the default Go package.

## Transition

1. Port `src/bin/mux_e2e/`, `src/bin/live_agents_test/`, and `workarounds/harness/antigravity/` canaries into Go under `cmd/` and `internal/workarounds/`, verifying `dev/checks/shell.nix` dry-run JSON parity.
2. Fold `config/go-extensions.{yaml,schema.yaml}` into `config/{defaults,schema}.yaml`, delete the temporary overlay files and inert Plan 17 HTTP-outbox keys, promote the Go package to `packages.<system>.agentelegraph` / `default` in `flake.nix`, switch `legacyPackages.<linux-system>.tests.federation-nspawn` to the default package (retiring the `"http"` transport branch in `tests/nspawn/federation_chaos.py`), and remove `agentelegraph-go` / `federation-nspawn-go` transition aliases.
3. Delete `Cargo.toml`, `Cargo.lock`, `src/`, `workarounds/`, `nix/crane.nix`, `dev/checks/rust.nix`, and unused `crane`/`cli-plugins` inputs, update `dev/flake-module.nix`, `AGENTS.md`, and `docs/`, and verify `nix flake check` plus `federation-nspawn`.
