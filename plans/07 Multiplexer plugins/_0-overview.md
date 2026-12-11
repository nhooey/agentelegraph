---
state: proposed
needs:
  - 06 Plugin runtime and config/goal
  - multiplexer-capability-contract
  - bundled-cmux-and-tmux-plugins
  - multiplexer-conformance-and-verify
  - nix-module-multiplexer-plugins
observed-commit: b784864
---

# Multiplexer plugins

## Observed state

Multiplexer integration in `agentelegraph` is hardcoded in two separate places: `src/launch/mux_title.rs` shells out directly to `cmux rename-tab`, `cmux rename-workspace`, and `tmux rename-window`, and `plugins/harnesses/opencode/agentelegraph.ts` duplicates those `cmux` and `tmux` invocations.
Neither path can query live multiplexer coordinates (`workspace`, `group`, `surface`, `title`, `metadata`) to enrich broker session metadata, nor dispatch optional multiplexer notifications or status badges.

## Non-goals

- General stdio JSON-RPC 2.0 framing, `OneShotPluginClient` / `SupervisedPluginClient`, unified `plugins:` YAML config parsing, and base Nix module scaffolding belong to [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md).
- Storage plugin RPCs, async `StorageBackend` refactoring, and external storage engines belong to [Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- Replacing the `tmux` or `cmux` test harness inside `src/bin/check_agy_workarounds/` or `src/bin/mux_e2e/` is out of scope because those developer test drivers intentionally orchestrate isolated multiplexer servers.
- Existing harness plugins already live under `plugins/harnesses/`; this plan adds `plugins/multiplexers/` alongside them without reorganizing existing harness directories.

## Rabbit holes

> [!WARNING]
> Do not block `agentelegraph launch`, `agentelegraph session-title`, or agent hooks when a multiplexer plugin is missing, slow, or fails; multiplexer calls stay strictly best-effort under tight one-shot timeouts with clean OSC 2 `/dev/tty` fallback.

- Do not leave hardcoded `cmux` or `tmux` binary names, subcommands, or env-var checks (`CMUX_SURFACE_ID`, `TMUX`) in core Rust (`src/launch/`, `src/hooks/`, `src/cli/`, `src/config/`) or in `plugins/harnesses/opencode/agentelegraph.ts` after extraction.
- Do not let `multiplexer/set_title` rename a workspace unless `options.sync_workspace: true` or workspace scope is explicitly requested.

## Architecture and domain split

This plan depends solely on [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md) and runs completely in parallel with [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) and [Unread timeout alerts](../05%20Unread%20timeout%20alerts/_0-overview.md):

- **Protocol:** bidirectional `multiplexer/*` capability contract (`detect`, `set_title`, optional `notify` and `status_badge`) and `MultiplexerDispatcher` with built-in OSC 2 `/dev/tty` fallback in `src/plugins/multiplexer.rs`.
- **Bundled plugins:** `plugins/multiplexers/cmux/` and `plugins/multiplexers/tmux/` packaged in `flake.nix`, removing hardcoded `cmux`/`tmux` invocations from `src/launch/mux_title.rs` and `plugins/harnesses/opencode/agentelegraph.ts` and attaching detected coordinates to session metadata.
- **Conformance:** reusable black-box conformance runner in `src/plugins/conformance.rs` and `agentelegraph plugin verify` CLI (`src/cli/plugin.rs`) covering core protocol and multiplexer checks against bundled `cmux`/`tmux` fixtures.
- **Packaging:** `services.agentelegraph.plugins.multiplexer.*` Nix module options, alias assertions, Darwin/Home Manager eval checks in `nix/checks/modules.nix`, and custom multiplexer plugin walkthrough in `README.md`.

```mermaid
flowchart LR
  runtime["Plugin runtime and config"]
  contract["Protocol (multiplexer/* contract)"]
  bundled["Bundled (cmux/tmux plugins and extraction)"]
  conformance["Conformance (suite and plugin verify CLI)"]
  packaging["Packaging (Nix module and README guide)"]

  runtime --> contract
  contract --> bundled
  bundled --> conformance
  bundled --> packaging
```

## Desired state

- `cmux` and `tmux` integration lives in bundled multiplexer plugins (`plugins/multiplexers/cmux/` and `plugins/multiplexers/tmux/`) supporting bidirectional `detect` (`{ matched, mux, workspace, group, surface, title, metadata }`), `set_title`, and optional `notify` and `status_badge` capabilities, leaving only a minimal built-in OSC 2 `/dev/tty` fallback in core and zero hardcoded `cmux` or `tmux` commands in core Rust or OpenCode plugin code.
- Session registration attaches non-empty `multiplexer/detect` coordinates (`mux`, `mux_workspace`, `mux_group`, `mux_surface`) into session metadata without core knowing any multiplexer specifics.
- `agentelegraph plugin verify` validates standalone external or bundled `multiplexer` plugin executables against the black-box conformance suite.
- `services.agentelegraph.plugins.multiplexer` in Darwin and Home Manager Nix modules wires bundled or external multiplexer plugin flake packages declaratively via `lib.getExe`.

### Check

- `cargo test` passes `MultiplexerDispatcher` tests, fake-`cmux`/`tmux` fixture tests, and `tests/plugin_conformance.rs` against bundled `cmux` and `tmux` plugins.
- `agentelegraph plugin verify --domain multiplexer` verifies bundled and mock multiplexer plugin binaries end to end.
- No hardcoded `cmux` or `tmux` CLI invocations remain in `src/launch/`, `src/hooks/`, `src/cli/`, or `plugins/harnesses/opencode/agentelegraph.ts`.
- `nix flake check` passes all Rust tests, Clippy lints, formatting checks, and Darwin/Home Manager multiplexer module evaluation checks.
