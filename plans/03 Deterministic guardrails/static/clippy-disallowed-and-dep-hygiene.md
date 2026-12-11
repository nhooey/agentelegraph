---
state: proposed
needs:
  - 02 DRY and crate adoption/goal
touches:
  - clippy.toml
  - deny.toml
  - flake.nix
  - nix/checks/default.nix
  - nix/checks/rust.nix
  - src/util/mod.rs
  - src/util/fs.rs
  - src/client/mod.rs
  - src/client/mcp.rs
observed-commit: b784864
---

# Clippy disallowed APIs and dependency hygiene

## Observed state

`Cargo.toml` denies `unwrap_used`, `expect_used`, `panic`, and `wildcard_enum_match_arm`, but no `clippy.toml` exists to enforce project-specific API boundaries at compile time:

- Callers can accidentally invoke `reqwest::Client::new` or `reqwest::get` without `.no_proxy()`, breaking localhost broker calls behind corporate or local HTTP proxies instead of routing through `BrokerClient` or `McpHttpClient`.
- Async modules can accidentally introduce `std::thread::sleep`, blocking Tokio reactor worker threads instead of calling `tokio::time::sleep`.
- Code can accidentally write state or secret files with non-atomic `std::fs::write` instead of `crate::util::fs::write_owner_only_atomic` or `write_atomic`.
- Modules can call `std::time::SystemTime::now` directly instead of centralizing wall-clock reads in `src/util/` (making future clock injection and virtual-clock testing harder).
- `nix/checks/` does not run `cargo-machete` or `cargo-deny`, so unused dependencies, unvetted licenses, or duplicate crate versions can accumulate unnoticed.

## Desired state

- `clippy.toml` at the repository root defines `disallowed-methods` (and `disallowed-types` where applicable) with clear `reason` messages pointing to the canonical replacement:
  - `reqwest::Client::new` and `reqwest::get` -> use `BrokerClient` or `McpHttpClient` (which configure `.no_proxy()`).
  - `std::thread::sleep` -> use `tokio::time::sleep` in async code (with explicit localized `#[allow(clippy::disallowed_methods)]` only in synchronous PTY/CLI helpers where truly needed).
  - `std::fs::write` -> use `crate::util::fs::write_owner_only_atomic` (for state/secret files) or `crate::util::fs::write_atomic` (with explicit localized `#[allow]` only in tests or non-state fixtures).
  - `std::time::SystemTime::now` -> use `crate::util::now_unix_ms` (or `crate::util::time`) so all wall-clock access flows through one seam.
- `deny.toml` configures offline `cargo-deny` checks for `[licenses]` (MIT/Apache-2.0/BSD/ISC/Unicode-3.0 allow-list) and `[bans]` (flagging unwanted duplicate majors and wildcards), skipping online advisory-database fetches inside sandboxed Nix builds.
- `nix/checks/rust.nix` (wired into `nix/checks/default.nix`) defines `agentelegraph-machete` (`cargo-machete`) and `agentelegraph-deny` (`cargo-deny check bans licenses`) checks, and `flake.nix` `extraAssetFilter` includes `clippy.toml` and `deny.toml` so `craneLib.cargoClippy` and `nix flake check` evaluate them cleanly.
- `flake.nix` `devshells.default.packages` ships `pkgs.cargo-machete` and `pkgs.cargo-deny` while keeping `devShells.default` free of `self.packages` and `craneLib.devShell { checks = self.checks.${system}; }` so `direnv` and `nix develop` stay instant across source edits.

## Transition

- Create `clippy.toml` declaring the disallowed methods (`reqwest::Client::new`, `reqwest::get`, `std::thread::sleep`, `std::fs::write`, `std::time::SystemTime::now`) with actionable replacement reasons.
- Add minimal, documented `#[allow(clippy::disallowed_methods)]` attributes strictly on the canonical wrapper definitions (`src/util/mod.rs`, `src/util/fs.rs`, `src/client/mod.rs`, `src/client/mcp.rs`) and audit any remaining call sites across `src/` and `tests/`.
- Create `deny.toml` configured for offline `bans` and `licenses` checks matching `Cargo.lock`.
- Update `flake.nix` (`extraAssetFilter` and `devshells.default.packages`, without referencing `self.packages` or `craneLib.devShell { checks = self.checks.${system}; }`) and `nix/checks/rust.nix` to include `clippy.toml`, `deny.toml`, `cargo-machete`, and `cargo-deny`.
- Run `cargo clippy --all-targets --all-features -- -D warnings`, `nix flake check`, and `nix-store --query --requisites "$(nix eval --raw .#devShells.<system>.default.drvPath)"` to verify zero disallowed-API, unused-dependency, or license/ban violations and confirm `devShells.default` excludes the repository's own compiled package `.drv`.
