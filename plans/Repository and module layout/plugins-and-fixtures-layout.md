---
state: implemented
needs: []
touches:
  - plugins/
  - tests/fixtures/
  - tests/
  - flake.nix
  - .claude-plugin/marketplace.json
observed-commit: a92ea30
---

# Plugins and test fixtures directory layout

## Observed state

`plugins/` places four client harness plugins (`antigravity/`, `claude/`, `codex/`, `opencode/`) directly at the top level, leaving no clean namespace separation for broker plugins (`storage/`, `multiplexers/`) planned in [Plugins](../Plugins/README.md).
`tests/fixtures/` holds 13 flat files mixing launch CLI mock scripts (`launch_*.sh`, `stalled_broker.sh`), Antigravity workaround canary mocks (`mock_agy_*.sh`), and multiplexer/live-verify test fixtures (`fake_cmux.py`, `test_cmux_adapter.sh`, `test_ink_prompt_regexes.sh`, `test_live_verify.py`, `test_mcp_client_and_mock_peer.py`).

## Desired state

- `plugins/` clearly separates client harness plugins from broker plugins:
  - `plugins/harnesses/antigravity/`
  - `plugins/harnesses/claude/`
  - `plugins/harnesses/codex/`
  - `plugins/harnesses/opencode/`
  - `plugins/multiplexers/` and `plugins/storage/` are established as the canonical sibling namespaces for broker plugins (populated by [Plugins](../Plugins/README.md)).
- `tests/fixtures/` groups test fixtures by test domain:
  - `tests/fixtures/launch/`: `launch_healthy_ok.sh`, `launch_path_trap.sh`, `launch_target_ok.sh`, `stalled_broker.sh`.
  - `tests/fixtures/mux/`: `fake_cmux.py`, `test_cmux_adapter.sh`, `test_ink_prompt_regexes.sh`, `test_live_verify.py`, `test_mcp_client_and_mock_peer.py`.
  - `tests/fixtures/agy/`: `mock_agy_exit_hang.sh`, `mock_agy_mcp_ready.sh`, `mock_agy_tmux_exit_hang.sh`.
- Every path reference in `flake.nix` (`agent-plugins-nix` plugin roots, `extraAssetFilter`, `mux-e2e-shellcheck`), `.claude-plugin/marketplace.json`, Rust integration tests (`tests/launch_cli.rs`, `tests/mux_e2e_driver.rs`, `tests/upstream_workaround_canaries.rs`), and docs is updated atomically so all flake outputs (`packages.*`, `checks.*`) remain identical in behavior.

## Transition

- Move `plugins/{antigravity,claude,codex,opencode}` under `plugins/harnesses/` using `git mv` and update plugin paths in `flake.nix`, `.claude-plugin/marketplace.json`, and any tests or docs referencing `plugins/<harness>`.
- Move `tests/fixtures/*` into `tests/fixtures/{launch,mux,agy}/` using `git mv` and update fixture path lookups in `tests/*.rs` and `flake.nix` (`mux-e2e-shellcheck`).
- Verify `cargo test`, `nix fmt`, and `nix flake check` pass cleanly including all plugin package outputs and `shellcheck` checks.
