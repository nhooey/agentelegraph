---
state: implemented
needs: [rust-workspace]
touches: [flake.nix, flake.lock]
observed-commit: 8922160
---

# Nix packaging

## Observed state

`flake.nix` provides only `treefmt` (`nixfmt`) and a dev shell containing `pkgs.git` plus skill reconciliation; it has no Rust toolchain, `rustfmt`, or `packages` output.

## Desired state

- `flake.nix` uses `crane` (`ipetkov/crane`) with a pinned Rust toolchain to cache dependency builds separately from crate sources.
- `packages.default` and `packages.agentelegraph` build the `agentelegraph` binary cleanly from `Cargo.lock`.
- `devshells.default` provides `cargo`, `rustc`, `clippy`, `rustfmt`, `rust-analyzer`, and `sqlite`.
- `treefmt` formats both Nix (`nixfmt`) and Rust (`rustfmt`) files.
- `nix flake check` runs formatting, `crane` clippy (`--all-targets -- --deny warnings`), and `crane` unit tests.

## Transition

- Add `crane` (and `rust-overlay` if pinning a specific toolchain) to `flake.nix` inputs and update `flake.lock`.
- Define `craneLib`, shared `cargoArtifacts`, `packages.agentelegraph`, `packages.default`, and `checks` (`clippy`, `tests`) in `perSystem`.
- Add Rust tooling to `devshells.default` and enable `programs.rustfmt.enable = true` in `treefmt`.
- Stage modified files and verify `nix fmt` and `nix flake check` pass.
