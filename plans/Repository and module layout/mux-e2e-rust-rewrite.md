---
state: implemented
needs: []
touches:
  - src/bin/mux_e2e/
  - tools/
  - tests/mux_e2e_driver.rs
  - flake.nix
  - Cargo.toml
  - AGENTS.md
  - README.md
observed-commit: a92ea30
---

# Pure-Rust mux-e2e driver replacing Bash, Python, and jq

## Observed state

`tools/agentelegraph-mux-e2e` and `tools/lib/` total 4,075 lines across 18 files: 2,825 lines of Bash (`agentelegraph-mux-e2e`, `mux_cmux.sh`, `mux_tmux.sh`, `reconcile.sh`, `role_launcher.sh`, `state_io.sh`, `teardown.sh`, `verify.sh`), 951 lines of Python (`live_verify.py`, `mcp_client.py`, `mock_peer.py`), and 299 lines of `jq` (`build_plan.jq`, `cmux_observe.jq`, `cmux_teardown_workspaces.jq`, `desired_spec.jq`, `observe_state.jq`, `rewrite_hooks.jq`, `tmux_observe.jq`).
Those scripts duplicate MCP Streamable HTTP client logic (`mcp_client.py`), mock peer loops (`mock_peer.py`), ANSI stripping, and SQLite/JSON state inspection that `agentelegraph` already implements in Rust, and require `flake.nix` to package a shell wrapper plus runtime `jq` and `python3` assets and maintain a separate `mux-e2e-shellcheck` list.

## Desired state

- A pure-Rust binary `src/bin/mux_e2e/` (installed as `agentelegraph-mux-e2e`) replaces `tools/agentelegraph-mux-e2e` and all of `tools/lib/{*.sh,*.py,*.jq}`:
  - `src/bin/mux_e2e/main.rs`: async Tokio entrypoint and exit-code mapping (`0`/`1`/`2`/`3`).
  - `src/bin/mux_e2e/cli.rs`: `clap` definitions preserving the exact `agentelegraph-mux-e2e` CLI contract (`run`, `plan`, `observe`, `apply`, `verify`, `teardown`, `--backend`, `--scenario`, `--agents`, `--checkpoints`, `--dry-run`, `--json`, `--run-id`, `--state-dir`).
  - `src/bin/mux_e2e/state.rs`: typed desired-spec, observed-state, and declarative plan structs (`serde_json`) replacing `desired_spec.jq`, `observe_state.jq`, `build_plan.jq`, and `state_io.sh`.
  - `src/bin/mux_e2e/reconcile.rs`: declarative diff/apply reconciliation loop and role launcher replacing `reconcile.sh`, `role_launcher.sh`, and `rewrite_hooks.jq`.
  - `src/bin/mux_e2e/mux_tmux.rs`: isolated `tmux` backend adapter replacing `mux_tmux.sh` and `tmux_observe.jq`.
  - `src/bin/mux_e2e/mux_cmux.rs`: `cmux` backend adapter replacing `mux_cmux.sh`, `cmux_observe.jq`, and `cmux_teardown_workspaces.jq`.
  - `src/bin/mux_e2e/mock_peer.rs`: in-process or subprocess mock peer reusing `agentelegraph`'s `BrokerClient` / MCP protocol DTOs instead of `mock_peer.py` and `mcp_client.py`.
  - `src/bin/mux_e2e/live_verify.rs`: live agent checkpoint and full-ring verification reusing `agentelegraph`'s `BrokerClient`, `rusqlite`, and `crate::util::ansi` instead of `live_verify.py`.
  - `src/bin/mux_e2e/verify.rs`: mock and live verification runner replacing `verify.sh`.
  - `src/bin/mux_e2e/teardown.rs`: deterministic workspace, server, and state teardown replacing `teardown.sh`.
- `nix run .#mux-integration-test` and the `devShells.default` command invoke the compiled Rust `agentelegraph-mux-e2e` binary directly with no `python3` or `jq` wrapper layer in `flake.nix`.
- `tools/agentelegraph-mux-e2e`, `tools/lib/*`, and the `agentelegraph-mux-e2e-assets` derivation in `flake.nix` are retired once `tests/mux_e2e_driver.rs` and `mux-e2e-cli` pass 100% against the Rust binary.
- Tiny ~10–30 line fake-executable `#!/bin/sh` stubs under `tests/fixtures/` remain shell intentionally because compiling separate Rust binaries for trivial mock CLIs adds build overhead without architectural benefit.

## Transition

- Implement `src/bin/mux_e2e/{main,cli,state,reconcile,verify,teardown,mux_tmux,mux_cmux,mock_peer,live_verify}.rs` and declare `[[bin]] name = "agentelegraph-mux-e2e" path = "src/bin/mux_e2e/main.rs"` in `Cargo.toml`.
- Switch `tests/mux_e2e_driver.rs`, `flake.nix` (`muxE2eApp`, `mux-e2e-cli`, `devshells.default`), `AGENTS.md`, and `README.md` to the Rust binary and verify full parity across `plan`, `observe`, `apply`, `verify`, `teardown`, `run`, `--dry-run`, `--json`, and exit codes `0`/`1`/`2`/`3`.
- Remove `tools/agentelegraph-mux-e2e`, `tools/lib/*`, and obsolete `tools/` shellcheck entries from `flake.nix`, keeping `tests/fixtures/` shell stubs intact under `shellcheck`.
- Verify `cargo test`, `cargo clippy --all-targets -- --deny warnings`, `nix fmt`, `nix flake check`, and `nix run .#mux-integration-test -- --help` pass cleanly.
