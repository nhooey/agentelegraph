---
state: approved
needs:
  - core-broker-display-and-tailnet-hardening
  - collapse-nix-modules-and-wire-shared-system-config
  - repair-e2e-drivers-and-clean-dead-test-fixtures
touches:
  - plugins/opencode/
  - dev/checks/default.nix
  - dev/checks/opencode.nix
  - flake.nix
  - assets.go
  - internal/core/harness/harness.go
  - internal/setup/
  - internal/muxe2e/reconcile.go
observed-commit: d4dd0e8
---

# OpenCode stateless HTTP wait and flake tests

## Observed state

`plugins/opencode/` maintains a custom stateful MCP JSON-RPC listener in `agentelegraph/listener.ts`, ignores `AGENTELEGRAPH_DISABLE` in tool hooks, omits the Go FNV-1a64 state-store filename suffix, ignores `config.yaml`, `display.programmatic_render: never`, and `multiplexer.{sync_title,fallback}`, fails to start the listener or sync title on auto-registering `wait`, omits `fetch()` timeouts, dies permanently after 20 failures, leaks `pendingWaitContext`, hardcodes `"0.1.0"`, and leaves its 1,243-LOC `agentelegraph.test.ts` unwired from `nix flake check`.

## Desired state

- The OpenCode listener calls stateless `POST /messages/wait` with `AbortSignal.timeout`, capped exponential backoff recovery (never dying permanently after 20 transient failures), and clean teardown on session deletion (per [Replace custom MCP clients in push-bridge and OpenCode with HTTP wait](../_1-decisions.md#replace-custom-mcp-clients-in-push-bridge-and-opencode-with-http-wait)).
- Tool hooks honor `AGENTELEGRAPH_DISABLE`, state-store filenames match Go's FNV-1a64 hash suffix, config loading honors system/user `config.yaml`, `display.programmatic_render: never`, and `multiplexer.{sync_title,fallback}` (with OSC 2 fallback), auto-registering `wait` starts the listener and syncs title, `pendingWaitContext` cleans up on error or completion, and plugin version matches the single-source version.
- When simplified plugin source stays under `1,000` LOC, OpenCode ships as standalone `plugins/opencode/agentelegraph.ts` without multi-file helper-directory plumbing in `flake.nix`, `assets.go`, `internal/core/harness/harness.go`, `internal/setup/`, `internal/muxe2e/reconcile.go`, or `dev/checks/default.nix`.
- `dev/checks/opencode.nix` (wired into `dev/checks/default.nix`) executes `node --test plugins/opencode/agentelegraph.test.ts` inside `nix flake check` using `pkgs.nodejs` native TypeScript type stripping.

### Check

- `nix flake check` runs and passes the OpenCode `node --test` derivation alongside `plugin-proxy-wiring` and Go tests.
- Unit tests in `plugins/opencode/agentelegraph.test.ts` verify `POST /messages/wait` listening, `AGENTELEGRAPH_DISABLE` bypass, Go-parity FNV-1a64 state filenames, `config.yaml` and `programmatic_render: never` handling, auto-register `wait` listener/title startup, `fetch` timeout abort, >20-failure recovery, `pendingWaitContext` cleanup, and OSC 2 fallback.

## Transition

1. Replace the stateful MCP JSON-RPC client in `plugins/opencode/agentelegraph/listener.ts` with stateless `POST /messages/wait`, removing duplicate display/envelope code where broker responses suffice.
2. Fix `AGENTELEGRAPH_DISABLE`, FNV-1a64 state paths, `config.yaml` + `programmatic_render` + `multiplexer.*` reading, auto-register `wait` startup, `AbortSignal.timeout`, capped recovery, `pendingWaitContext` cleanup, and version stamping.
3. Measure resulting plugin LOC; if cleanly under `1,000` LOC, collapse back into `plugins/opencode/agentelegraph.ts` and delete multi-file helper installer plumbing across Nix and Go.
4. Add `dev/checks/opencode.nix` running `node --test` via `pkgs.nodejs`, wire it into `dev/checks/default.nix`, and expand `plugins/opencode/agentelegraph.test.ts`.
