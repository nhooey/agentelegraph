---
state: implemented
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - docs/plugin-protocol.md
  - internal/config/model.go
  - internal/config/loader.go
  - internal/config/validate.go
  - internal/config/secret_source.go
  - internal/config/archive.go
  - internal/config/archive_test.go
  - internal/config/config_test.go
  - internal/cli/flags.go
  - internal/cli/config_cmds.go
  - internal/cli/cli_test.go
  - internal/cli/launch_cmd.go
  - internal/launch/mux_title.go
  - internal/muxe2e/reconcile.go
  - internal/natsfed/config.go
  - internal/natsfed/natsfed_test.go
  - internal/natsfed/resilience_and_security_test.go
  - internal/server/tailnet_daemon_test.go
  - nix/nspawn/federation-nodes.nix
  - nix/modules/common-options.nix
  - nix/modules/common/
  - nix/modules/darwin.nix
  - nix/modules/home-manager.nix
  - nix/modules/nixos.nix
  - dev/checks/modules/
  - tests/conformance/testdata/canary.yaml
observed-commit: d4dd0e8
---

# Collapse config schema and multiplexer contract

## Observed state

`config/defaults.yaml`, `config/schema.yaml`, `internal/config/`, `internal/cli/flags.go`, and `docs/plugin-protocol.md` retain over 1,000 lines of unimplemented `plugins.{storage,multiplexer}` external-plugin scaffolding, `--storage-backend`, and Rust HTTP-era `federation.peers.<id>.url`.
In addition, `parseEnvScalarOrYAML` corrupts string env overrides (`""`, `"  "`, `"::"`, `"1234"`, `"0"`, `"bot: "`), `cli/flags.go` ignores explicit empty-string overrides and keeps dead `*Set` booleans, `validate.go` lacks `uint64 -> int64/time.Duration` upper-bound guards and re-wraps `SecretSource` errors verbosely.

## Desired state

- `plugins:` (`plugins.storage.*`, `plugins.multiplexer.{order,plugins}`, `StartupMode`, `RestartPolicy`), `--storage-backend`, `docs/plugin-protocol.md`, and `federation.peers.<id>.url` are absent across defaults, JSON Schema, Go config structs/validators, CLI flags, `internal/natsfed/config.go`, `nix/nspawn/federation-nodes.nix`, and Nix module option schemas (per [Remove phantom plugins tree and add top-level multiplexer section](../_1-decisions.md#remove-phantom-plugins-tree-and-add-top-level-multiplexer-section) and [Remove federation peer HTTP url and require leaf_url](../_1-decisions.md#remove-federation-peer-http-url-and-require-leaf_url)).
- Top-level `multiplexer:` (`sync_title: true`, `fallback: osc2` | `none`) and required `federation.peers.<id>.leaf_url` are validated strictly in Draft 2020-12 JSON Schema and `internal/config/validate.go`, `internal/launch/mux_title.go` and `internal/cli/launch_cmd.go` read `cfg.Multiplexer`, `internal/muxe2e/reconcile.go` injects `AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE=false`, and `internal/config/archive.go` compiles globs via `core.CompileGlob`.
- `parseEnvScalarOrYAML` preserves string types for schema-string keys (including `""`, `"  "`, `"::"`, `"1234"`, `"0"`, `"bot: "`), `cli/flags.go` honors explicit empty overrides via `pflag.FlagSet.Changed` without dead `*Set` fields, `validate.go` bounds `uint64` duration/byte config values safely against `int64` overflow, and `SecretSource`/identity validation error formatting is deduplicated.

### Check

- `go test -race ./internal/config/... ./internal/cli/... ./internal/natsfed/... ./internal/launch/... ./internal/server/...` passes tests verifying rejection of `plugins.*` and `federation.peers.<id>.url`, acceptance of `multiplexer.*` and `leaf_url`-only peers, typed `AGENTELEGRAPH__*` string env overrides, empty CLI flag overrides, and `uint64` upper-bound rejection.
- `nix flake check` passes cleanly after updating Nix option references in `nix/modules/common/`, `nix/nspawn/federation-nodes.nix`, and `dev/checks/modules/` so no intermediate commit breaks module evaluation.

## Transition

1. Remove `plugins.*` and `federation.peers.<id>.url`, add `multiplexer.{sync_title,fallback}`, make `leaf_url` required in `config/defaults.yaml` and `config/schema.yaml`, and delete `docs/plugin-protocol.md`.
2. Update `internal/config/{model,loader,validate,secret_source,archive}.go` to match the schema, implement schema-typed `parseEnvScalarOrYAML`, switch `archive.go` globs to `core.CompileGlob`, add `uint64` upper-bound checks, and simplify `SecretSource` error wrapping.
3. Clean `internal/cli/flags.go` (drop `--storage-backend` and dead `*Set` fields, fix empty overrides), update `internal/launch/mux_title.go`, `internal/cli/launch_cmd.go`, `internal/muxe2e/reconcile.go` (`AGENTELEGRAPH__MULTIPLEXER__SYNC_TITLE=false`), `internal/natsfed/`, and `internal/server/tailnet_daemon_test.go`.
4. Remove `plugins.*` / `peer.url` / `mkExternalPluginSubmodule` / `mkPluginPackages` from `nix/modules/common-options.nix`, `nix/modules/common/`, `nix/modules/{darwin,home-manager,nixos}.nix`, `nix/nspawn/federation-nodes.nix`, and `dev/checks/modules/` (adding `multiplexer.{syncTitle,fallback}` and required `leafUrl`) so `nix flake check` stays green ahead of [02 Collapse Nix modules and wire shared system config](<02 Collapse Nix modules and wire shared system config.md#desired-state>).
