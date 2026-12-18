---
state: implemented
needs:
  - 02 DRY and crate adoption/goal
touches:
  - clippy.toml
  - deny.toml
  - dev/checks/default.nix
  - dev/checks/rust.nix
  - dev/flake-module.nix
  - nix/crane.nix
  - src/bin/live_agents_test/runner.rs
  - src/bin/mux_e2e/mock_peer/mod.rs
  - src/bin/mux_e2e/reconcile/config.rs
  - src/bin/mux_e2e/reconcile/mod.rs
  - src/bin/mux_e2e/reconcile/tests.rs
  - src/bin/mux_e2e/verify/mod.rs
  - src/cli/broker/credentials.rs
  - src/cli/daemon/push_bridge.rs
  - src/cli/harness/launch/mod.rs
  - src/config/tests/mod.rs
  - src/hooks/antigravity/prompt_submit.rs
  - src/hooks/antigravity/state_cache.rs
  - src/launch/mux_title.rs
  - src/proxy/transport.rs
  - src/setup/mod.rs
  - src/util/fs.rs
  - src/util/mod.rs
  - src/util/path.rs
  - tests/config_cli.rs
  - tests/e2e_broker/cancellation.rs
  - tests/e2e_broker/delivery.rs
  - tests/e2e_broker/display.rs
  - tests/e2e_broker/lifecycle.rs
  - tests/e2e_broker/policy.rs
  - tests/e2e_broker/sessions.rs
  - tests/e2e_broker/support.rs
  - tests/launch_cli.rs
  - tests/mux_e2e_driver/regressions.rs
  - tests/preview_cli.rs
  - workarounds/harness/antigravity/src/canaries/mock_server.rs
  - workarounds/harness/antigravity/src/canaries/runtime.rs
---

# Clippy disallowed APIs and dependency hygiene

## Observed state

`Cargo.toml` denies `unwrap_used`, `expect_used`, `panic`, and `wildcard_enum_match_arm`, and `dev/flake-module.nix` already ships `pkgs.cargo-machete` inside the opt-in `devshells.analysis` shell alongside `ast-grep`, `cargo-modules`, and `nix-tree`.
However, no `clippy.toml` enforces project-specific API boundaries at compile time, `dev/checks/rust.nix` does not yet run `cargo-machete` or `cargo-deny` inside `nix flake check`, and `devshells.analysis` does not yet ship `pkgs.cargo-deny`:

- Callers can accidentally invoke `reqwest::Client::new` or `reqwest::get` without `.no_proxy()`, breaking localhost broker calls behind HTTP proxies instead of routing through `BrokerClient` or `McpHttpClient`.
- Async modules can accidentally introduce `std::thread::sleep`, blocking Tokio reactor worker threads instead of calling `tokio::time::sleep`.
- Code can accidentally write state or secret files with non-atomic `std::fs::write` instead of `crate::util::fs::write_owner_only_atomic` or `write_atomic`.
- Modules can call `std::time::SystemTime::now` directly instead of routing wall-clock reads through `src/util/` (and `BrokerService`'s injectable `Clock` from Plan `12`).

## Desired state

- `clippy.toml` at the repository root defines `disallowed-methods` (and `disallowed-types` where applicable) with clear `reason` messages pointing to the canonical replacement:
  - `reqwest::Client::new` and `reqwest::get` -> use `BrokerClient` or `McpHttpClient` (which configure `.no_proxy()`).
  - `std::thread::sleep` -> use `tokio::time::sleep` in async code (with localized `#[allow(clippy::disallowed_methods)]` only in synchronous PTY/CLI helpers where truly needed).
  - `std::fs::write` -> use `crate::util::fs::write_owner_only_atomic` (for state/secret files) or `crate::util::fs::write_atomic` (with localized `#[allow]` only in tests or non-state fixtures).
  - `std::time::SystemTime::now` -> use `crate::util::now_unix_ms` (or `BrokerService`'s injectable `Clock`) so wall-clock access flows through one seam.
- `deny.toml` configures offline `cargo-deny` checks for `[licenses]` (MIT/Apache-2.0/BSD/ISC/Unicode-3.0 allow-list) and `[bans]` (flagging unwanted duplicate majors and wildcards), skipping online advisory-database fetches inside sandboxed Nix builds.
- `nix/crane.nix` `extraFilesets` includes `clippy.toml` and `deny.toml`, and `dev/checks/rust.nix` (wired into `dev/checks/default.nix`) defines `agentelegraph-machete` (`cargo-machete`) and `agentelegraph-deny` (`cargo-deny check bans licenses`) checks.
- `dev/flake-module.nix` adds `pkgs.cargo-deny` to `devshells.analysis` (alongside `pkgs.cargo-machete`), keeping `devshells.default` lean and free of `self.packages`.

## Transition

- Create `clippy.toml` declaring the disallowed methods (`reqwest::Client::new`, `reqwest::get`, `std::thread::sleep`, `std::fs::write`, `std::time::SystemTime::now`) with actionable replacement reasons.
- Add minimal, documented `#[allow(clippy::disallowed_methods)]` attributes strictly on the canonical wrapper definitions (`src/util/mod.rs`, `src/util/fs.rs`, `src/client/mod.rs`, `src/client/mcp.rs`) and audit any remaining call sites across `src/` and `tests/`.
- Create `deny.toml` configured for offline `bans` and `licenses` checks matching `Cargo.lock`.
- Update `nix/crane.nix` (`extraFilesets`), `dev/checks/rust.nix`, `dev/checks/default.nix`, and `dev/flake-module.nix` (`devshells.analysis`) to run `cargo-machete` and `cargo-deny` offline in `nix flake check`.
- Run `cargo clippy --workspace --all-targets -- -D warnings` and `nix flake check` to verify zero disallowed-API, unused-dependency, or license/ban violations.
