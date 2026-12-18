---
state: proposed
needs:
  - 03 Deterministic guardrails/goal
touches:
  - dev/flake-module.nix
  - mutants.toml
  - tests/skill_and_hook_evals.rs
  - tests/fixtures/evals/
observed-commit: 9c9f6b6
---

# Targeted mutation testing and skill/hook evals

## Observed state

Test coverage in `src/broker/` and `src/launch/exit_banner.rs` is measured only by passing assertions, with no mutation-testing signal showing whether assertions actually fail when boundary conditions, auth checks, or banner matchers are mutated.
Similarly, `skills/agentelegraph/SKILL.md` and the harness hooks (`src/hooks/claude/`, `src/hooks/antigravity/`, `plugins/`) have no automated fixture-based eval suite measuring whether documented workflows and hook behaviors catch real failure modes or whether prose rules should be pushed down into deterministic checks.

## Desired state

- `mutants.toml` (and `pkgs.cargo-mutants` in `dev/flake-module.nix` `devshells.analysis`, keeping `devShells.default` lean and free of `self.packages` and `craneLib.devShell { checks = self.checks.${system}; }`) configures fast, targeted mutation testing scoped to `src/broker/` and `src/launch/exit_banner.rs` (avoiding whole-workspace mutation slowness), using the existing `cargo-nextest` runner for parallel mutant evaluation.
- Every surviving mutant in `src/broker/` (auth checks, TTL boundaries, wakeup notifications, revocation guards) and `src/launch/exit_banner.rs` (ANSI/banner matching, UUID extraction) is either killed by a targeted test or explicitly documented as equivalent.
- An automated, offline fixture-based eval suite (`tests/skill_and_hook_evals.rs` + `tests/fixtures/evals/`) validates `skills/agentelegraph/SKILL.md` and harness hooks empirically:
  - Verifies every MCP tool name, CLI subcommand, config key, and workflow invariant referenced in `skills/agentelegraph/SKILL.md` matches the live binary and schema (zero stale skill prose).
  - Replays realistic recorded harness hook transcripts (Claude Code, Antigravity, Codex) through `agentelegraph hook ...` and asserts expected session registration, secret caching, surface tracking, and exit-banner handling.
  - Provides a repeatable regression baseline so mechanical rules discovered in skill/hook evals are promoted into deterministic Clippy, schema, or unit checks rather than left as prose.

## Transition

- Add `mutants.toml` targeting `src/broker/` and `src/launch/exit_banner.rs` and expose `pkgs.cargo-mutants` in `dev/flake-module.nix` `devshells.analysis` without adding `self.packages` or `craneLib.devShell { checks = self.checks.${system}; }`.
- Run a baseline `cargo mutants` pass over the targeted modules, add tests to kill non-equivalent surviving mutants, and document the command in developer docs.
- Create fixture transcripts under `tests/fixtures/evals/` and implement `tests/skill_and_hook_evals.rs` validating `skills/agentelegraph/SKILL.md` consistency and end-to-end hook behavior across harnesses.
- Run `cargo test --test skill_and_hook_evals` and `nix flake check` to verify the offline eval suite passes cleanly.
