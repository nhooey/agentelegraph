---
state: implemented
needs:
  - go-module-nix-build-and-pure-domain-core
  - pure-query-engine-awareness-alerts-and-display-ir
---

# Go workspace and pure core

Establish the `CGO_ENABLED=0` Go module, Nix build and lint checks, layered YAML configuration loader reusing tracked `config/defaults.yaml` and `config/schema.yaml`, and the immutable pure functional core (`internal/core/`) covering identities, messaging state transitions, additive policy grants, uniform queries, alerts, and Display IR.

## Desired state

- Root `go.mod`, `nix/go.nix`, and `dev/checks/go.nix` build `packages.<system>.agentelegraph-go` reproducibly with `CGO_ENABLED=0` while running `go test -race`, `golangci-lint`, and `govulncheck` in `nix flake check` without affecting Rust checks.
- Embedded `config/defaults.yaml` and `config/schema.yaml` drive layered config loading (`defaults` → system YAML → user YAML → `AGENTELEGRAPH__*` env → CLI flags) with strict Draft 2020-12 schema validation and shared env/file `SecretSource` resolution.
- `internal/core/` implements immutable domain value types, `BrokerState` (returning `(nextState, outcome, []DomainEvent)` with typed errors), additive default-deny `PolicyConfig`, uniform `Query` evaluation, `caller_awareness`, synthetic alerts, and `DisplayIR` matching Rust behavior identically.

### Check

- `go test -race ./internal/core/... ./internal/config/...` passes all unit, table-driven, and golden Display IR snapshot tests.
- `nix flake check` builds `packages.<system>.agentelegraph-go` and passes Go lint/test checks alongside the unchanged Rust check suite.

## Scope boundaries

### Non-Goals

- SQLite persistence and `rapid` differential storage tests (owned by `sqlite-storage-and-differential-verification-goal`).
- Network I/O, HTTP/MCP handlers, NATS, `tsnet`, or CLI commands (owned by Domains `03` through `06`).

## Leaf split

- `01 Go module Nix build and pure domain core.md`: root `go.mod`, `nix/go.nix`, `dev/checks/go.nix`, layered config loader over tracked `config/`, and pure `internal/core/` model, state machine, and policy engine.
- `02 Pure query engine awareness alerts and display IR.md`: pure uniform `Query` evaluator, `caller_awareness` and closed-loop unread resolution, alert builders, and `DisplayIR` humble renderers with golden parity.
