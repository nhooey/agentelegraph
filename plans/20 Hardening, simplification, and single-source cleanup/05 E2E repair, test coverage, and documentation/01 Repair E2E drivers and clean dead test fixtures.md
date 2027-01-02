---
state: implemented
needs:
  - hooks-state-client-credentials-and-setup-hardening
touches:
  - cmd/agentelegraph-live-test/
  - internal/muxe2e/observe.go
  - internal/muxe2e/reconcile.go
  - internal/muxe2e/muxe2e_test.go
  - tests/fixtures/
  - dev/checks/shell.nix
  - docs/assets/banner.jpg
  - internal/launch/pty_test.go
  - internal/workarounds/runtime.go
  - internal/workarounds/runtime_test.go
  - internal/workarounds/scripts/
  - nix/nspawn/federation-nodes.nix
observed-commit: d4dd0e8
---

# Repair E2E drivers and clean dead test fixtures

## Observed state

`cmd/agentelegraph-live-test/runner.go` fails with HTTP `401` on unauthenticated `Query(IncludeBody: true)`, and `prompts.go` carries dead `ProtocolScenario` helpers.
`internal/muxe2e/` silently passes live body assertions on stale messages when `m.Body == nil`, fails teardown `POST /waiters/cancel` with `403`, and ignores `--transport stdio-proxy` on OpenCode and Codex; meanwhile, six dead Rust-era shell scripts remain in `tests/fixtures/`, `docs/assets/banner.jpg` is unused, `nix/nspawn/federation-nodes.nix` installs unused `jq`/`python3`, and `pty_test.go` / `workarounds/runtime.go` embed inline shell scripts.

## Desired state

- `cmd/agentelegraph-live-test/runner.go` authenticates body queries (or queries metadata-only plus authenticated per-session bodies) with zero HTTP `401` failures, and dead `ProtocolScenario` code in `prompts.go` / `main_test.go` is deleted.
- `internal/muxe2e/observe.go` requires non-nil matching message bodies when `bodySubstring != ""`, `reconcile.go` authenticates teardown `POST /waiters/cancel` with the session secret (or admin token) without `403`, and OpenCode and Codex respect `--transport stdio-proxy`.
- The six unreferenced shell scripts in `tests/fixtures/` (`launch_path_trap.sh`, `stalled_broker.sh`, `mock_agentapi.sh`, `mock_agy_exit_hang.sh`, `mock_agy_mcp_ready.sh`, `mock_agy_tmux_exit_hang.sh`), unused `docs/assets/banner.jpg`, and unused `jq`/`python3` packages in `nix/nspawn/federation-nodes.nix` are absent, while `internal/launch/pty_test.go`'s mock script lives in `tests/fixtures/launch/` and `internal/workarounds/runtime.go`'s canary scripts live in embedded `internal/workarounds/scripts/` (inside `nix/go.nix`'s `buildSrc`), all checked by `shellcheck` in `dev/checks/shell.nix`.

### Check

- `go test -race ./cmd/agentelegraph-live-test/... ./internal/muxe2e/... ./internal/launch/... ./internal/workarounds/...` passes regression tests for authenticated live-test queries, non-nil body matching, authenticated teardown cancel, `--transport stdio-proxy` wiring, and standalone script fixtures.
- `nix flake check` passes `mux-e2e-shellcheck`, `mux-e2e-cli`, `agy-workaround-canary`, and `nspawn-nodes-eval`.

## Transition

1. Fix authenticated message querying in `cmd/agentelegraph-live-test/runner.go` and delete dead `ProtocolScenario` code.
2. Fix `m.Body == nil` matching in `internal/muxe2e/observe.go`, authenticate teardown `POST /waiters/cancel` and honor `--transport stdio-proxy` on OpenCode/Codex in `internal/muxe2e/reconcile.go`, and add unit tests in `muxe2e_test.go`.
3. Delete the six dead fixture scripts under `tests/fixtures/`, delete `docs/assets/banner.jpg`, remove unused `jq`/`python3` from `nix/nspawn/federation-nodes.nix`, extract `pty_test.go`'s script into `tests/fixtures/launch/` and `workarounds/runtime.go`'s scripts into `//go:embed`-backed `internal/workarounds/scripts/` (so `check-agy-workarounds` compiles inside `buildSrc`), and update `shellcheckScripts` in `dev/checks/shell.nix`.
