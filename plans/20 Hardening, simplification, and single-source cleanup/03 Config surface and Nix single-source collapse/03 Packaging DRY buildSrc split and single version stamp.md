---
state: implemented
touches:
  - nix/go.nix
  - nix/harness-permissions.nix
  - flake.nix
  - dev/flake-module.nix
  - dev/checks/go.nix
  - dev/checks/harness-permissions.nix
  - dev/checks/default.nix
  - internal/version/
  - internal/cli/root.go
  - internal/server/http.go
  - internal/proxy/state.go
observed-commit: d4dd0e8
---

# Packaging DRY buildSrc split and single version stamp

## Observed state

`nix/go.nix` feeds one `src` fileset containing `.golangci.yml`, `tests/conformance/`, `tests/fixtures/`, and `plugins/opencode/agentelegraph.test.ts` into production Go builds, invalidating binary caches on test-only edits.
In addition, `nix/harness-permissions.nix` repeats the 16-command allow list three times, `checkAgyWorkaroundsApp` is duplicated between `flake.nix` and `dev/flake-module.nix`, and `"0.7.0"` is hardcoded across Go packages, Nix derivations, and plugin definitions.

## Desired state

- `nix/go.nix` exports `buildSrc` (built via `lib.fileset.difference` to exclude `.golangci.yml`, `tests/`, and `plugins/opencode/agentelegraph.test.ts` without enumerating `plugins/opencode/agentelegraph/`), `checkSrc` (full test and lint sources for `dev/checks/go.nix`), `tsOmitTags`, and `version` so test-only edits do not rebuild production binaries.
- `nix/harness-permissions.nix` defines one shared subcommand list mapped into Antigravity, Claude Code, and Grok permission syntaxes with identical evaluated outputs.
- `checkAgyWorkaroundsApp` is defined in one place and reused across `flake.nix` and `dev/flake-module.nix`.
- One canonical `version` value from `nix/go.nix` stamps `internal/version.Version` via `-ldflags -X` (retained as `var Version = version.Version` in `internal/cli/root.go` for compatibility with callers while replacing duplicated literals in `server/http.go` and `proxy/state.go`), stamps `grok-plugin` and `openCodePlugin`, and is enforced across all four static `plugin.json` manifests (`antigravity`, `claude`, `codex`, `grok`) in `flake.nix` / `dev/checks/default.nix`.

### Check

- `nix flake check` passes `harness-permissions`, `plugin-proxy-wiring`, `go-test`, `go-conformance`, `go-lint`, and `agy-workaround-canary`.
- `nix build .#agentelegraph .#agentelegraph-slim --no-link` succeeds and `agentelegraph --version` prints the single-source stamped version.

## Transition

1. Introduce `internal/version/version.go` holding `var Version`, keep `var Version = version.Version` in `internal/cli/root.go` (so parallel `push_bridge_cmd.go` callers keep compiling), and rewire `internal/server/http.go` and `internal/proxy/state.go` to read `version.Version`.
2. Split `buildSrc` (using `lib.fileset.difference` against `plugins/opencode/agentelegraph.test.ts` so future single-file OpenCode collapse stays safe) vs `checkSrc`, export `tsOmitTags` and `version`, pass `-X github.com/nhooey/agentelegraph/internal/version.Version=${version}` in `nix/go.nix`, and update `dev/checks/go.nix` to consume `goBuild.checkSrc`.
3. Deduplicate `nix/harness-permissions.nix` into a shared command list, deduplicate `checkAgyWorkaroundsApp` between `flake.nix` and `dev/flake-module.nix`, and verify `plugin.json` version parity across all four manifests in `dev/checks/default.nix`.
