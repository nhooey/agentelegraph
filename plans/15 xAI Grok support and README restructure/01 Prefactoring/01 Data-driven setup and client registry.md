---
state: implemented
touches:
  - src/setup/mod.rs
  - src/cli/config/setup.rs
  - src/cli/args.rs
observed-commit: d50c901
---

# Data-driven setup and client registry

## Observed state

`plan_setup` in `src/setup/mod.rs` takes separate positional `existing_opencode_json` and `existing_claude_desktop_json` parameters, `merge_claude_desktop_mcp_config` duplicates JSON object merging logic, and `src/cli/config/setup.rs` hardcodes the `--direct-http` desktop warning and empty-client `--clients` help string.

## Desired state

- `plan_setup` accepts `existing_files: &BTreeMap<PathBuf, String>` (populated by `plan_setup_from_disk` from the selected clients' merge-target paths) so adding JSON-merged clients never changes its signature.
- Desktop `mcpServers` JSON clients are described by one declarative table/spec (config directory resolver, filename, server key, transport policy, and CLI label) sharing a single non-destructive `merge_mcp_servers_json` helper.
- `detect_installed_clients`, `--direct-http` stdio-only fallback notices, and the empty-selection help line in `src/cli/config/setup.rs` derive dynamically from the shared client metadata table with zero behavior change for existing clients.

### Check

- All existing `src/setup/mod.rs` and CLI setup tests pass with identical planned paths, file contents, `/nix/store` symlink guards, and `--direct-http` warnings for `agy`, `claude`, `claude-desktop`, `codex`, and `opencode`.
- Unit tests verify `merge_mcp_servers_json` preserves unrelated keys in both `StdioProxy` and `DirectHttp` modes and rejects non-object JSON or invalid `mcpServers` values cleanly.

## Transition

1. Introduce `DesktopJsonClientSpec` and shared `merge_mcp_servers_json` in `src/setup/mod.rs` covering both stdio-only and transport-aware `mcpServers` entries.
2. Refactor `plan_setup` and `plan_setup_from_disk` to pass `existing_files: &BTreeMap<PathBuf, String>` keyed by target config path, updating existing unit test call sites cleanly.
3. Replace hardcoded desktop detection, `--direct-http` stdio-only warnings, and client-list strings in `src/setup/mod.rs` and `src/cli/config/setup.rs` with queries against the client metadata table.
4. Run `cargo test` to verify zero behavioral regression before landing any xAI setup changes.
