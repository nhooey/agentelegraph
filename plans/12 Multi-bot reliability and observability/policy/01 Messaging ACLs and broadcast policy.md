---
state: implemented
needs:
  - permanent-bot-identities
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - src/broker/identities.rs
  - src/broker/options.rs
  - src/broker/send.rs
  - src/broker/service.rs
  - src/broker/tests/
  - src/cli/daemon/serve.rs
  - src/config/
  - src/core/mod.rs
  - src/core/model/mod.rs
  - src/core/policy.rs
  - src/server/http.rs
  - tests/config_cli.rs
  - tests/e2e_broker/
---

# Messaging ACLs and broadcast policy

## Observed state

`BrokerService::send_message` (`src/broker/send.rs`) blocks sender spoofing and enforces `min_recipients` / `max_recipients` guards on `to_filter`, but any authenticated session can send a direct message to any other registered session or broadcast to every matching peer via `to_filter`.
Multi-bot deployments have no declarative way to restrict which bots may message specific peers or which bots are authorized to broadcast to the team.

## Desired state

- `sessions.identities.<session_id>` (`StaticIdentityConfig` in `src/config/model.rs`, resolved into `ResolvedStaticIdentity` in `src/broker/identities.rs`) supports an optional `roles: Vec<String>` list (default `[]`, validated as non-empty role names without a leading `role:` prefix, whitespace, control characters, or `*`/`?` wildcards).
- `config/defaults.yaml`, `config/schema.yaml`, and `PolicyConfig` (`src/core/policy.rs`, re-exported by `src/config/model.rs` and threaded through `BrokerOptions`) define a purely additive, order-independent `policy` section modeled after Tailscale Grants:
  - `policy.enforce: bool` (default `false`; when `policy.grants` is empty and `policy.enforce` is `false`, policy enforcement is inactive so zero-config interactive sessions stay open; setting `enforce: true` with empty `grants` locks down all sends as deny-all).
  - `policy.grants: Vec<PolicyGrant>` (default `[]`) where each `#[serde(deny_unknown_fields)]` grant declares non-empty `from: Vec<String>`, non-empty `to: Vec<String>`, and optional `broadcast: bool` (default `false`), with zero `deny` rules.
  - Each selector in `from` and `to` matches either a permanent identity role (`role:<name>`) or a case-sensitive session ID / `*` / `?` glob pattern.
- A pure functional evaluator in `src/core/policy.rs` (`evaluate_direct_send`, `evaluate_broadcast_send`, reusing `crate::core::filter::glob_match`) evaluates direct and broadcast sends deterministically and order-independently ahead of storage writes:
  - When `policy.grants` is non-empty or `policy.enforce` is `true`, evaluation is strictly default-deny with purely additive grants.
  - A direct send `(from, to)` succeeds iff at least one grant matches both `from` and `to`.
  - A `to_filter` broadcast (including `dry_run: true`) succeeds iff at least one `broadcast: true` grant matches `from` AND for every matched recipient `to`, at least one `broadcast: true` grant matches both `from` and `to`; otherwise the entire fan-out fails atomically before any count guard, `dry_run` preview, or SQLite write.
- Denied sends return a typed `DomainError::PolicyDenied` mapped to HTTP `403 Forbidden` in `message_domain_error_status` (`src/server/http.rs`) with a clear reason naming the caller and violated policy without disclosing unauthorized peer session IDs.
- End-to-end integration tests under `tests/e2e_broker/` (over real HTTP `POST /messages/send` + MCP `send_message` + WAL SQLite) verify zero-config open mode, explicit `enforce: true` deny-all lock-down, role-to-role / role-to-glob / session-to-role additive grants, `403 Forbidden` / MCP error (`PolicyDenied`) with zero SQLite rows on unauthorized direct sends, and atomic zero-row rejection (including `dry_run: true`) on unauthorized or partially-covered `to_filter` broadcasts.

## Transition

1. Add `roles: Vec<String>` to `StaticIdentityConfig` (`src/config/model.rs`) and `ResolvedStaticIdentity` (`src/broker/identities.rs`), add additive `PolicyConfig` and `PolicyGrant` (`src/core/policy.rs`, re-exported from `src/config/model.rs`), update `config/defaults.yaml` and `src/config/validate.rs`, regenerate `config/schema.yaml`, and thread `PolicyConfig` and identity roles through `BrokerOptions` and `BrokerService` (`src/broker/options.rs`, `src/broker/service.rs`, `src/cli/daemon/serve.rs`).
2. Implement the pure additive grant evaluator (`evaluate_direct_send`, `evaluate_broadcast_send`, `validate_role_name`, `validate_policy_selector`) in `src/core/policy.rs` reusing `crate::core::filter::glob_match` (`src/core/filter.rs`) and add `DomainError::PolicyDenied` in `src/core/model/mod.rs`.
3. Wire policy evaluation into `BrokerService::send_single_message` and `BrokerService::send_filtered_message` (`src/broker/send.rs`) ahead of storage writes, count guards, and `dry_run` previews, and map `DomainError::PolicyDenied` to HTTP `403 Forbidden` in `message_domain_error_status` (`src/server/http.rs`).
4. Add config validation unit and CLI tests (`src/config/tests/`, `tests/config_cli.rs`), exhaustive pure policy unit tests (`src/core/policy.rs`), broker unit tests (`src/broker/tests/policy.rs`), and end-to-end multi-bot grant and role tests (`tests/e2e_broker/policy.rs`) verifying open mode, deny-all lock-down, role and glob grants, order-independence, `403 PolicyDenied`, and zero-row atomic broadcast rejection without peer ID disclosure.
