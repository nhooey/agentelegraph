---
state: proposed
needs:
  - permanent-bot-identities
touches:
  - config/defaults.yaml
  - config/schema.yaml
  - src/broker/send.rs
  - src/broker/service.rs
  - src/cli/daemon/serve.rs
  - src/config/
  - src/core/mod.rs
  - src/core/model/mod.rs
  - src/core/policy.rs
  - src/server/http.rs
  - tests/config_cli.rs
  - tests/e2e_broker/
observed-commit: 9c9f6b6
---

# Messaging ACLs and broadcast policy

## Observed state

`BrokerService::send_message` (`src/broker/send.rs`) blocks sender spoofing and enforces `min_recipients` / `max_recipients` guards on `to_filter`, but any authenticated session can send a direct message to any other registered session or broadcast to every matching peer via `to_filter`.
Multi-bot deployments have no declarative way to restrict which bots may message specific peers or which bots are authorized to broadcast to the team.

## Desired state

- `config/defaults.yaml`, `config/schema.yaml`, and `PolicyConfig` (`src/config/model.rs`, threaded through `BrokerOptions`) define a `policy` section:
  - `policy.default_allow: bool` (default `true`, preserving open zero-config behavior).
  - `policy.allow_broadcast_by_default: bool` (default `true`, settable to `false` to require explicit broadcast grants).
  - `policy.rules: Vec<MessagingPolicyRule>` where each `#[serde(deny_unknown_fields)]` rule matches a non-empty `from` session glob (`*` / `?`) and declares optional `allow_to: Vec<String>`, `deny_to: Vec<String>`, and `allow_broadcast: Option<bool>`.
- A pure functional evaluator in `src/core/policy.rs` (`evaluate_direct_send`, `evaluate_broadcast_send`, reusing `crate::core::filter::glob_match`) evaluates direct and broadcast sends deterministically ahead of storage writes:
  - Explicit `deny_to` rules always take precedence over `allow_to` and `default_allow`.
  - When `to_filter` is used (including `dry_run: true`), the sender must be permitted to broadcast (`allow_broadcast`) AND permitted to message every matched target; if broadcast is disallowed or any matched target is denied, the entire fan-out fails atomically before any row is written.
- Denied sends return a typed `DomainError::PolicyDenied` mapped to HTTP `403 Forbidden` in `message_domain_error_status` (`src/server/http.rs`) with a clear reason naming the caller and violated policy without disclosing unauthorized peer session IDs.
- End-to-end integration tests under `tests/e2e_broker/` (over real HTTP `POST /messages/send` + MCP `send_message` + WAL SQLite) verify allowed peer sends succeed, `deny_to` and `default_allow: false` sends fail with HTTP `403 Forbidden` / MCP error (`PolicyDenied`) and zero rows written, and unauthorized `to_filter` broadcasts fail atomically with zero rows written to any matched recipient.

## Transition

1. Add `PolicyConfig` and `MessagingPolicyRule` to `src/config/model.rs`, `config/defaults.yaml`, and `src/config/validate.rs`, regenerate `config/schema.yaml`, and thread `PolicyConfig` through `BrokerOptions` in `src/broker/service.rs` and `src/cli/daemon/serve.rs`.
2. Implement the pure policy evaluator (`evaluate_direct_send`, `evaluate_broadcast_send`) in `src/core/policy.rs` reusing `crate::core::filter::glob_match` (`src/core/filter.rs`) and add `DomainError::PolicyDenied` in `src/core/model/mod.rs`.
3. Wire policy evaluation into `BrokerService::send_single_message` and `BrokerService::send_filtered_message` (`src/broker/send.rs`) before any SQLite writes, and map `DomainError::PolicyDenied` to HTTP `403 Forbidden` in `message_domain_error_status` (`src/server/http.rs`).
4. Add config validation tests in `tests/config_cli.rs`, exhaustive unit tests in `src/core/policy.rs` (default-open, default-deny, `deny_to` precedence, glob rules, broadcast gating, atomic fan-out rejection), and end-to-end multi-bot ACL tests in `tests/e2e_broker/` verifying allowed sends, `403 PolicyDenied` on `deny_to` and `default_allow: false`, and zero-row atomic rejection on unauthorized `to_filter` broadcasts.
