---
state: implemented
needs:
  - shared-secret-source-and-http-auth-seams
  - typed-node-and-peer-addressing-seams
touches:
  - Cargo.toml
  - config/defaults.yaml
  - config/schema.yaml
  - src/config/model.rs
  - src/config/schema.rs
  - src/config/validate.rs
  - src/config/tests/validation.rs
  - src/broker/options.rs
  - src/cli/daemon/serve.rs
observed-commit: 25a09db
---

# Node identity and federation config schema

## Observed state

`AppConfig` (`src/config/model.rs`) and `config/defaults.yaml` have no `node` or `federation` sections, and `url` (`2.5.9`) is present only transitively in `Cargo.lock` rather than declared directly for endpoint validation.

## Desired state

- `AppConfig` and `config/defaults.yaml` add top-level `node` (`id: null`) and `federation` (`mode: disabled | peer | relay`, `peers: {}`, `default_relay: null`, `max_concurrent_peers`, `request_timeout_ms`, `initial_backoff_ms`, `max_backoff_ms`, `relay_pull_interval_seconds`) sections with `#[serde(deny_unknown_fields)]` and updated `config/schema.yaml`.
- Each `federation.peers.<node_id>` entry declares `url` (validated with `url::Url::parse` requiring `http` or `https` scheme and non-empty host), mutually exclusive `secret_env` or `secret_file` (reusing `SecretSource`, forbidding inline plaintext secrets), optional `via` relay peer alias, `trusted_relay: bool`, and `relay_for_nodes: Vec<String>` allow-list.
- Config validation rejects enabling `federation.mode != disabled` without a valid `node.id`, rejects a peer key equal to `node.id`, rejects unknown `via` / `default_relay` aliases, rejects `relay_for_nodes` on peers with `trusted_relay: false`, and enforces positive bounded timeout/backoff/concurrency invariants.
- Startup in `src/cli/daemon/serve.rs` resolves configured peer secrets into an immutable `ResolvedFederationConfig` passed through `BrokerOptions`, keeping single-host startup untouched when `federation.mode == disabled`.

### Check

- `src/config/tests/validation.rs` covers shipped defaults loading, `config/schema.yaml` parity (`render_schema_yaml()`), valid `peer` and `relay` configs, and every invalid combination (missing `node.id`, self-peer, malformed URL, conflicting/missing `secret_env`/`secret_file`, unknown `via` alias, and zero backoff/timeout).
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Declare `url = "2"` directly in `Cargo.toml` (matching `Cargo.lock` `2.5.9`).
2. Add `NodeConfig`, `FederationConfig`, `FederationMode`, and `FederationPeerConfig` structs in `src/config/model.rs`, defaults in `config/defaults.yaml`, sparse-override entries in `src/config/schema.rs`, and regenerate `config/schema.yaml`.
3. Implement validation in `src/config/validate.rs` reusing `SecretSource` and `NodeId::parse`, then wire startup resolution into `BrokerOptions` and `src/cli/daemon/serve.rs`.
