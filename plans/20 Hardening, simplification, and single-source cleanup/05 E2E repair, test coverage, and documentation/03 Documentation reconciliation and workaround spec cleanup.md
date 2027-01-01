---
state: approved
needs:
  - collapse-nix-modules-and-wire-shared-system-config
  - logging-archive-cli-display-overrides-and-unified-mux
  - hooks-state-client-credentials-and-setup-hardening
  - push-bridge-http-wait-simplification
  - opencode-stateless-http-wait-and-flake-tests
  - storage-codec-indexing-and-tieredstore-consolidation
  - repair-e2e-drivers-and-clean-dead-test-fixtures
touches:
  - README.md
  - skills/agentelegraph/SKILL.md
  - docs/networking.md
  - docs/multi-bot-workflows.md
  - docs/cli-and-mcp.md
  - docs/harnesses.md
  - docs/development.md
  - docs/storage-and-archive.md
  - internal/workarounds/spec.go
  - internal/workarounds/workarounds_test.go
observed-commit: d4dd0e8
---

# Documentation reconciliation and workaround spec cleanup

## Observed state

`README.md` contradicts itself on federation (`:86`) and TLS/bearer auth (`:81`), omits `nixosModules` and `docs/storage-and-archive.md`, `docs/networking.md` contradicts `tsnet`/TLS auth (`:16`) and direct+fallback routing (`:101`), `docs/multi-bot-workflows.md` drifts on line `94`, `docs/cli-and-mcp.md` omits `GET /federation/status`, Grok transcript paths, `proxy.*`, and `logging.level` while referencing removed `plugins.*`, `skills/agentelegraph/SKILL.md` retains an internal `flash_lite` note and inaccurate Grok correlation note, and `internal/workarounds/spec.go` lists stale file paths (`internal/launch/pty.go`, `internal/hooks/decision.go`).

## Desired state

- `README.md` accurately states embedded NATS federation support, documents the exact loopback/VPN vs `tsnet` TLS/auth boundary, links `docs/storage-and-archive.md`, and documents `nixosModules`, `darwinModules`, `homeManagerModules`, and shared Nix system config.
- `docs/networking.md`, `docs/multi-bot-workflows.md`, `docs/cli-and-mcp.md`, `docs/harnesses.md`, `docs/development.md`, and `docs/storage-and-archive.md` describe top-level `multiplexer.*`, `leaf_url`-only federation peers, `GET /federation/status`, `logging.level`, `proxy.*`, Grok transcript resolution, `internal/mux`, `internal/pushbridge`, and the simplified storage/alert internals with zero references to `plugins.*`, `--storage-backend`, `docs/plugin-protocol.md`, or `ClaimDue*Alerts`.
- `skills/agentelegraph/SKILL.md` omits the internal `flash_lite` note and accurately describes Grok correlation plus the supported CLI and configuration flags.
- `internal/workarounds/spec.go` maps every `WorkaroundFiles` and `WorkaroundSymbols` entry to tracked repository paths and live symbols, verified by a unit test in `internal/workarounds/workarounds_test.go`.

### Check

- `markdown-sentence-per-line README.md skills/agentelegraph/SKILL.md docs/*.md` exits `0`.
- `go test -race ./internal/workarounds/...` asserts every `WorkaroundFiles` path in `probeSpecs` exists in the repository.
- `git grep -n "plugin-protocol\|storage-backend\|plugins\.storage\|plugins\.multiplexer\|flash_lite"` returns zero hits across `README.md`, `skills/`, and `docs/`.

## Transition

1. Audit `README.md`, `docs/*.md`, and `skills/agentelegraph/SKILL.md` against `agentelegraph config print-default` and `agentelegraph --help` output after all implementation leaves land so every example YAML, flag, and route matches reality.
2. Update `probeSpecs` in `internal/workarounds/spec.go` against tracked repository paths (`pty_runner.go`, `hooks.go`, etc.) and add a path-existence test in `internal/workarounds/workarounds_test.go` so future file moves break unit tests immediately.
