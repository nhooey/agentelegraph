---
id: e2e-repair-test-coverage-and-documentation-goal
state: approved
needs:
  - repair-e2e-drivers-and-clean-dead-test-fixtures
  - test-coverage-gaps-and-flake-timeout-hardening
  - documentation-reconciliation-and-workaround-spec-cleanup
---

# E2E repair, test coverage, and documentation

Fixes broken live and multiplexer E2E test drivers, removes dead fixtures and inline test scripts, closes critical test coverage gaps and timeout flakes, and brings all documentation and workaround specs into alignment with the hardened codebase.

## Desired state

- **Working E2E drivers and clean fixtures:** `agentelegraph-live-test` queries messages without HTTP `401`, `agentelegraph-mux-e2e` rejects stale/nil-body matches, authenticates teardown `POST /waiters/cancel` without `403`, and honors `--transport stdio-proxy` on OpenCode and Codex; dead Rust shell fixtures, unused `docs/assets/banner.jpg`, dead `ProtocolScenario`, and unused `nspawn` packages are removed, and inline shell scripts in Go tests live in tracked fixture files.
- **Hardened flake checks and coverage:** `dev/checks/go.nix` exercises the 13 `tsOmitTags`, `dev/checks/shell.nix` checks `turn1-mcp-race`, real-world concurrency/proxy/Grok/federation/nspawn coverage gaps are closed, and short `1s`–`5s` test timeouts and `reserveFreePort` races are eliminated.
- **Accurate, contradiction-free documentation:** `README.md`, `SKILL.md`, `docs/*.md`, and `internal/workarounds/spec.go` accurately reflect federation, TLS/auth boundaries, `multiplexer.*`, `leaf_url`-only peers, shared Nix system config, `nixosModules`, `GET /federation/status`, `logging.level`, `proxy.*`, Grok correlation, and actual Go source paths.

### Check

- `nix flake check` passes all Go (`-race`, `notsnet`, `tsOmitTags`), conformance, lint, shell, OpenCode, and Nix module checks cleanly.
- `markdown-sentence-per-line README.md skills/agentelegraph/SKILL.md docs/*.md` passes with zero errors, and `agentelegraph-mux-e2e plan` plus `check-agy-workarounds --dry-run --json` succeed.

## Scope boundaries

### Non-Goals

- Closing Plan `11` (`11 Programmatic and low-turn messaging`) is already complete on `master` (PR `#328`).
- Wiring `plugins/opencode/agentelegraph.test.ts` into `nix flake check` is owned by [04 Go and OpenCode deep simplification](<../04 Go and OpenCode deep simplification/_0-overview.md#desired-state>).

## Leaves

- [01 Repair E2E drivers and clean dead test fixtures](<01 Repair E2E drivers and clean dead test fixtures.md>): fix `live-test` `401` and `mux-e2e` nil-body/`403`/transport bugs, delete 6 dead fixtures, `banner.jpg`, `ProtocolScenario`, and unused nspawn packages, and extract inline shell scripts.
- [02 Test coverage gaps and flake timeout hardening](<02 Test coverage gaps and flake timeout hardening.md>): add `tsOmitTags` and `turn1-mcp-race` flake checks, add missing `bindBarrier`/cancel/push-restore/proxy/Grok/federation/nspawn tests, and harden short timeouts and `reserveFreePort` races.
- [03 Documentation reconciliation and workaround spec cleanup](<03 Documentation reconciliation and workaround spec cleanup.md>): fix all `README.md`, `SKILL.md`, `docs/`, and `internal/workarounds/spec.go` contradictions and stale references.
