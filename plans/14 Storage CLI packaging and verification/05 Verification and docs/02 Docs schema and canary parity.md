---
state: implemented
needs:
  - unified-cli-shell-and-protocol-parity
  - nix-config-serve-and-setup-parity
touches:
  - README.md
  - docs/
  - skills/agentelegraph/SKILL.md
  - workarounds/harness/antigravity/Cargo.toml
  - workarounds/harness/antigravity/src/canaries/probes/screen.rs
  - workarounds/harness/antigravity/src/canaries/cli.rs
  - src/bin/mux_e2e/verify/mod.rs
  - tests/integration/config_cli.rs
observed-commit: d0c971c
---

# Documentation, schema, CLI help, and canary utility parity

## Observed state

Project documentation and help strings contradict current behavior across `README.md`, `docs/{cli-and-mcp,development,harnesses,multi-bot-workflows,networking,plugin-protocol}.md`, and `skills/agentelegraph/SKILL.md` (claiming loopback-only bind without `allowed_hosts`, recommending deprecated `storage.synchronous`/`launch.sync_*` keys, stating `messages` limits as `50`/`200` instead of `100`/`1000`, citing pre-refactor paths and 5 tools instead of 6, omitting newer `DomainError` variants and `launch`/`hooks` flags), `workarounds/harness/antigravity/src/canaries/probes/screen.rs` duplicates a hand-rolled `strip_ansi` instead of using `anstyle-parse`, and `tests/integration/config_cli.rs` validates YAML snippets only from `docs/networking.md` and `docs/multi-bot-workflows.md`.

## Desired state

- `README.md`, `docs/`, and `skills/agentelegraph/SKILL.md` accurately reflect non-loopback `server.allowed_hosts` / `server.allowed_origins` and authenticated `POST /waiters/cancel`, metadata-only `agentelegraph unread` (`--include-body`), `messages` `100`/`1000` limits, canonical `plugins.*` configuration keys, all six compact MCP tools, current source paths, current `DomainError` variants, and current `launch`/`hooks` CLI options, with strictly one sentence per line and zero private paths.
- `workarounds/harness/antigravity/Cargo.toml` adds already-pinned `anstyle-parse = "1"`, `workarounds/harness/antigravity/src/canaries/probes/screen.rs` replaces its hand-rolled `strip_ansi` with `anstyle_parse::{Parser, Perform}` (matching `src/util/ansi.rs`), and stale canary/verifier path references in `workarounds/harness/antigravity/src/canaries/cli.rs` and `src/bin/mux_e2e/verify/mod.rs` match the real layout.
- `tests/integration/config_cli.rs` validates YAML snippets across `docs/cli-and-mcp.md`, `docs/harnesses.md`, `docs/networking.md`, `docs/multi-bot-workflows.md`, `README.md`, and `skills/agentelegraph/SKILL.md`, and verifies sparse user YAML fixtures against `config/schema.yaml`.

### Check

- `cargo test --test integration config_cli` passes expanded YAML-snippet and sparse-schema validation across all six doc files.
- `nix run .#check-agy-workarounds -- --dry-run` and `nix flake check` pass cleanly, and Markdown formatting checks confirm one sentence per line across every touched `.md` file.

## Transition

1. Reconcile `README.md`, `docs/*.md`, `skills/agentelegraph/SKILL.md`, `workarounds/harness/antigravity/src/canaries/cli.rs`, and `src/bin/mux_e2e/verify/mod.rs` with the hardened configuration, CLI, protocol, and file-layout contracts.
2. Add pinned `anstyle-parse = "1"` to `workarounds/harness/antigravity/Cargo.toml` and replace hand-rolled `strip_ansi` in `workarounds/harness/antigravity/src/canaries/probes/screen.rs` with `anstyle_parse::{Parser, Perform}`.
3. Expand `tests/integration/config_cli.rs` to extract and validate YAML snippets from all documentation files plus sparse user YAML fixtures against `config/schema.yaml`.
