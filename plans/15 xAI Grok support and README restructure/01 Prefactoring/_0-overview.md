---
state: implemented
needs:
  - data-driven-setup-and-client-registry
  - harness-adapter-launch-and-credential-seams
---

# Prefactoring

Behavior-preserving preparatory refactorings that eliminate fixed harness counts, positional setup arguments, and Codex-only launch assumptions before adding xAI support.

## Desired state

- `src/setup/mod.rs` accepts an existing-files map and a declarative desktop JSON MCP registry rather than per-client positional arguments and hardcoded desktop branches.
- `HarnessAdapter`, `src/launch/mod.rs`, `src/hooks/state_store.rs`, and `src/cli/broker/credentials.rs` derive harness lookup order, state subdirectories, ambient session-ID env vars, fresh-launch env scrubbing, and pre-exec HTTP pre-registration from `Harness::ALL` and trait methods.
- Existing tests and observable CLI, setup, launch, and hook behaviors remain unchanged.

### Check

- `cargo test` and `nix flake check` pass unchanged after each prefactoring commit before any xAI code is introduced.
- Adding a new `Harness` variant or JSON MCP desktop client requires updating only its adapter/registry entry and exhaustive enum match arms rather than resizing fixed arrays or modifying `plan_setup` signatures.

## Scope boundaries

### Non-Goals

- Adding `Harness::Grok`, `SetupClient::AgentsWindow`, or any user-visible xAI feature (owned by `02 xAI Grok MVP and Agents Window`).
- Extracting shared `SessionStart`/`PreToolUse`/`PostToolUse` hook helpers (owned by `04 Grok hooks and permissions`, directly ahead of Grok hooks).

## Leaf split

- `01 Data-driven setup and client registry.md`: replace positional `existing_*` parameters with a `BTreeMap<PathBuf, String>` snapshot and factor a reusable desktop `mcpServers` JSON merger and client metadata table.
- `02 Harness adapter launch and credential seams.md`: generalize fixed `[Harness; 4]` arrays, `CredentialResolutionContext` fields, `should_scrub_codex_thread_id`, and `pre_register_codex_session` into `HarnessAdapter`-driven abstractions.
