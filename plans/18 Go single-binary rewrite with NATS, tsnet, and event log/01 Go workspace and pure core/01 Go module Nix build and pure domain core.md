---
state: implemented
touches:
  - go.mod
  - go.sum
  - assets.go
  - config/go-extensions.yaml
  - config/go-extensions.schema.yaml
  - nix/go.nix
  - flake.nix
  - dev/flake-module.nix
  - dev/checks/default.nix
  - dev/checks/go.nix
  - internal/config/
  - internal/core/
observed-commit: a30e16b
---

# Go module Nix build and pure domain core

## Observed state

The repository builds exclusively via Rust (`Cargo.toml`, `nix/crane.nix`, `dev/checks/rust.nix`) with `src/config/` and `src/core/` owning layered YAML configuration, typed IDs, additive `PolicyConfig`, and `BrokerState`.
No Go module, Nix `buildGoModule` derivation, or Go domain core exists.

## Desired state

- Root `go.mod` and `assets.go` embed tracked `config/defaults.yaml`, `config/schema.yaml`, coexistence overlay `config/go-extensions.{yaml,schema.yaml}`, `migrations/*.sql`, and `skills/agentelegraph/SKILL.md` directly via `//go:embed` with zero duplicated tracked files and zero edits to Rust-validated `config/{defaults,schema}.yaml`.
- `nix/go.nix` packages `packages.<system>.agentelegraph-go` using `pkgs.buildGoModule` with `env.CGO_ENABLED = 0`, `-trimpath`, and `-ldflags="-s -w"`, wired alongside unchanged Rust packages in `flake.nix`, `dev/flake-module.nix`, and `dev/checks/go.nix` (`go test -race`, `golangci-lint`, `govulncheck`).
- `internal/config/` parses layered configuration (`defaults.yaml` merged with `go-extensions.yaml` → system config → user config → `AGENTELEGRAPH__*` env overrides → CLI overrides) using `go.yaml.in/yaml/v3` (`v3.0.6`), validates strictly against the merged Draft 2020-12 schema (`config/schema.yaml` + `config/go-extensions.schema.yaml`) via `github.com/santhosh-tekuri/jsonschema/v6` (`v6.0.3`), and resolves `SecretSource` strictly from env vars or runtime files with zero inline YAML secrets.
- `internal/core/` provides pure, immutable, expression-oriented value types (`SessionId`, `MessageId`, `NodeId`, `PeerAddress`, `EnvelopeId` UUIDv7 via `github.com/google/uuid` `v1.6.0`, `SessionSecret` with `crypto/subtle.ConstantTimeCompare`, `TimestampMs`), order-independent additive default-deny `PolicyConfig` (matching `*`/`?` across `/` via `github.com/gobwas/glob` `v1.1.0`), and `BrokerState` transitions returning `(nextState, outcome, []DomainEvent)` with typed errors and zero I/O.

### Check

- `go test -race ./internal/config/... ./internal/core/...` verifies every validation rule in `config/schema.yaml`, `SecretSource` env/file exclusivity, `NodeId`/`PeerAddress`/`EnvelopeId` bounds, order-independent `PolicyConfig` local/federated/broadcast evaluation (including non-disclosure on `PolicyDenied`), and `BrokerState` register/send/drain/ack/revoke transitions.
- `nix flake check` passes `agentelegraph-go` build, `go-test`, `go-lint`, and all unchanged Rust checks.

## Transition

1. Initialize root `go.mod`, `assets.go`, empty coexistence overlay stubs `config/go-extensions.{yaml,schema.yaml}`, `nix/go.nix`, and `dev/checks/go.nix`, wiring `packages.<system>.agentelegraph-go` in `flake.nix` and Go dev tools (`go`, `gopls`, `golangci-lint`, `govulncheck`) into `dev/flake-module.nix`.
2. Implement `internal/config/` layered YAML merging over `config/defaults.yaml` + `config/go-extensions.yaml`, strict Draft 2020-12 schema validation against `config/schema.yaml` + `config/go-extensions.schema.yaml`, and injectable `SecretSource` loading matching every rule in `src/config/`.
3. Port `internal/core/` model types, `PolicyConfig`, and pure `BrokerState` transitions (emitting typed `[]DomainEvent` stubs consumed by Domain `05`) with comprehensive unit tests mirroring `src/core/policy.rs`, `src/core/model/tests.rs`, and `src/core/state/tests.rs`.
