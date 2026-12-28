---
state: implemented
touches:
  - src/core/harness/mod.rs
  - src/core/harness/antigravity.rs
  - src/core/harness/claude.rs
  - src/core/harness/codex.rs
  - src/core/harness/opencode.rs
  - src/launch/mod.rs
  - src/cli/harness/launch/mod.rs
  - src/hooks/state_store.rs
  - src/cli/broker/credentials.rs
observed-commit: d50c901
---

# Harness adapter launch and credential seams

## Observed state

`src/hooks/state_store.rs` hardcodes `[Harness; 4]` arrays, `src/cli/broker/credentials.rs` stores four separate per-harness path fields and hardcodes `CLAUDE_SESSION_ID` lookup, and `src/launch/mod.rs` plus `src/cli/harness/launch/mod.rs` hardcode Codex-specific names (`should_scrub_codex_thread_id`, `codex_pre_registered`, `pre_register_codex_session`).

## Desired state

- `HarnessAdapter` exposes declarative seams for `state_subdir()`, `ambient_session_id_env_var()`, `fresh_launch_scrub_env_vars()`, and `supports_launch_pre_register()` so adding a harness requires zero special-case branches in launch or credential resolution.
- `DEFAULT_VENDOR_LOOKUP_ORDER` and `vendor_lookup_order` in `src/hooks/state_store.rs` derive their length and order from `Harness::ALL` with zero magic array lengths.
- `CredentialResolutionContext` stores harness state directories in a `BTreeMap<Harness, &Path>` (with convenience constructors preserving test ergonomics) and iterates generically over harnesses with an `ambient_session_id_env_var()` as well as cross-directory `session_id` lookup.
- `src/launch/mod.rs` and `src/cli/harness/launch/mod.rs` scrub `adapter.fresh_launch_scrub_env_vars()` on fresh non-resume launches and generalize pre-exec HTTP pre-registration into `pre_register_harness_session(harness, ...)` and `LaunchPromptOptions::pre_registered_before_exec`.

### Check

- Existing unit and integration tests for `launch`, `state_store`, `credentials`, and `harness` pass with identical launch command lines, scrubbed env vars, and credential resolution precedence for `agy`, `claude`, `codex`, and `opencode`.
- `cargo clippy --all-targets` passes with zero warnings under `wildcard_enum_match_arm = "deny"`.

## Transition

1. Add `state_subdir`, `ambient_session_id_env_var`, `fresh_launch_scrub_env_vars`, and `supports_launch_pre_register` methods (with safe defaults) to `HarnessAdapter` in `src/core/harness/mod.rs` and implement the overrides on `ClaudeCodeAdapter` and `CodexAdapter`.
2. Replace hardcoded `[Harness; 4]` arrays in `src/hooks/state_store.rs` with `Harness::ALL`-derived constants/slices and delegate `harness_state_subdir` to `HarnessAdapter::state_subdir`.
3. Refactor `CredentialResolutionContext` and `resolve_credentials_with` in `src/cli/broker/credentials.rs` to look up harness state dirs via a map and iterate `Harness::ALL` for env-keyed and `session_id`-scanned caches while preserving Antigravity conversation/surface priority.
4. Generalize `should_scrub_codex_thread_id`, `LaunchPromptOptions::codex_pre_registered`, `HarnessLaunchArgInput::codex_pre_registered_hint`, and `pre_register_codex_session` in `src/launch/mod.rs` and `src/cli/harness/launch/mod.rs` to dispatch via `HarnessAdapter`.
