---
state: implemented
needs:
  - broker-prefactoring
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - src/broker/identities.rs
  - src/broker/mod.rs
  - src/broker/options.rs
  - src/broker/register.rs
  - src/broker/service.rs
  - src/cli/daemon/serve.rs
  - src/config/
  - src/core/model/session.rs
  - src/core/state.rs
  - src/storage/contract_tests.rs
  - src/storage/mod.rs
  - src/storage/sqlite/sessions.rs
  - tests/config_cli.rs
  - tests/e2e_broker/sessions.rs
---

# Permanent bot identities across vendor switches

## Observed state

`SqliteStore::register_sql` (`src/storage/sqlite/sessions.rs`) keys `sessions` by `session_id` and updates `vendor` in place on `ON CONFLICT(session_id)`, so pending messages stay attached to `session_id`.
However, `session_secret` is generated dynamically at first registration and cached separately inside each harness, and `config/defaults.yaml` provides no way to declare permanent named bots with pre-provisioned credentials; switching a bot (such as `"hank"`) from Claude Code to Codex without a clean exit or manual secret transfer fails with `DomainError::UnauthorizedSession` (HTTP `409 Conflict` without secret or `403 Forbidden` with wrong secret) until `sessions.ttl_seconds` expires.

## Desired state

- `config/defaults.yaml`, `config/schema.yaml`, and `SessionsConfig` (`src/config/model.rs`) define an optional `sessions.identities` map keyed by `session_id` (`BTreeMap<String, StaticIdentityConfig>`, defaulting to empty `{}`), where each `#[serde(deny_unknown_fields)]` entry specifies one secret source (`secret_env` or `secret_file`), optional `description`, and `allow_takeover: bool` (default `true`).
- Configuration validation (`src/config/validate.rs`) rejects identities with invalid `session_id`, missing or ambiguous secret sources (both `secret_env` and `secret_file` set, or neither), or blank resolved secrets; plaintext inline secret fields are forbidden by `#[serde(deny_unknown_fields)]`.
- When a `register` request targets a configured identity:
  - Presenting the matching configured secret succeeds immediately even while another harness holds an active listener under that `session_id` (when `allow_takeover: true`), updates `vendor`, `workspace`, and `mode`, cancels any parked `WakeupHub` waiter or `PushChannelRegistry` subscriber on the superseded harness, keeps all pending and historical messages intact, and retains the configured secret.
  - Presenting a missing or wrong secret always fails with `DomainError::UnauthorizedSession` (HTTP `409 Conflict` when omitted, `403 Forbidden` when mismatched), even after `sessions.ttl_seconds` expires or `exited_at` is set, preventing unauthenticated hijacking of permanent bot names.
- Dynamic sessions omitted from `sessions.identities` retain standard registration, TTL reclaim, and clean-exit semantics unchanged.
- End-to-end tests in `tests/e2e_broker/sessions.rs` (backed by `ManualClock` and WAL SQLite) and `tests/config_cli.rs` verify permanent identity config checks, zero-TTL-wait `claude-code` -> `codex` vendor takeover with superseded-waiter cancellation and pending-message inheritance, and unauthorized-takeover rejection both live and past TTL expiry.

## Transition

1. Add `StaticIdentityConfig` and `sessions.identities: BTreeMap<String, StaticIdentityConfig>` to `src/config/model.rs`, `config/defaults.yaml`, and `src/config/validate.rs`, and regenerate `config/schema.yaml`.
2. Add a pure secret-resolution helper (reading `secret_env` or trimmed `secret_file` contents at broker startup and validating via `SessionSecret::parse`) and thread resolved static identity secrets through `BrokerOptions` in `src/broker/service.rs` and `src/cli/daemon/serve.rs`.
3. Update `decide_registration` / `resolve_registration` (`src/core/model/session.rs`), `BrokerState::register` (`src/core/state.rs`), `SqliteStore::register_sql` (`src/storage/sqlite/sessions.rs`), and `BrokerService::register` (`src/broker/register.rs`) to enforce configured-identity secret verification, block unauthenticated TTL/exit reclaim of permanent identities, and call `WakeupHub::cancel_waiter` + `PushChannelRegistry::unregister` on authorized vendor takeover.
4. Add config validation tests in `src/config/tests.rs` and `tests/config_cli.rs`, `decide_registration` unit tests, `src/storage/contract_tests.rs` parity cases, and an end-to-end workflow test in `tests/e2e_broker/sessions.rs` where `"hank"` registers on `claude-code` with `secret_env`/`secret_file`, exchanges messages with `"agnes"`, switches to `codex` with zero TTL wait (superseding Claude's parked waiter and inheriting queued pending messages), and rejects unauthorized takeover attempts both live and after advancing `ManualClock` past TTL expiry.
