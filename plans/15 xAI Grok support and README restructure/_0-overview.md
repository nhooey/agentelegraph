---
state: proposed
needs:
  - prefactoring-goal
  - xai-grok-mvp-and-agents-window-goal
  - restructure-readme-and-vendor-harness-matrix
  - grok-hooks-and-permissions-goal
---

# xAI Grok support and README restructure

Add first-class xAI support for Grok Build CLI (`grok`) and Agents Window desktop while refactoring `setup`, `launch`, credential lookup, and lifecycle hook seams so every new harness plugs into data-driven abstractions rather than per-vendor branches.
Restructure `README.md` and align `docs/harnesses.md` so first-time readers immediately understand why to use `agentelegraph`, what is supported grouped by vendor and CLI versus Desktop surface, and where architectural boundaries sit (including Tailscale for cross-machine networking over the internet).

| Before | After |
| --- | --- |
| Four CLI harnesses (`agy`, `claude`, `codex`, `opencode`) and one hardcoded desktop target (`claude-desktop`) with positional `existing_*` setup args, fixed `[Harness; 4]` arrays, and Codex-only launch scrubbing and pre-registration | Five CLI harnesses (`+ grok`) and data-driven desktop JSON MCP setup (`+ agents-window`) backed by `BTreeMap` config snapshots, `Harness::ALL`-derived credential lookup, generic launch scrubbing/pre-registration, and shared lifecycle hook helpers |
| `grok` CLI has no `HarnessAdapter`, plugin bundle, launcher, credential store, `wake_command` recipe, hooks, or Nix permission rules | Day-1 `grok` CLI MCP/plugin/launch/credential/`wake_command` support plus smoke-gated Phase 2 hooks (`SessionStart`, 6-tool `PreToolUse`, `PostToolUse`, `summary.json` title parity), Nix permissions, and E2E coverage |
| `README.md` opens with terminal art and a flat 12-bullet feature list without a clear motivation section, vendor-grouped CLI/Desktop table, or explicit networking/wakeup boundary guide | `README.md` leads with the problem and value proposition, presents a vendor-grouped CLI and Desktop capabilities matrix, and states exact boundaries (loopback vs. Tailscale/WireGuard/SSH, no UI automation, and remote-HTTPS-only cloud apps) |

**Scope:** Feature addition, preparatory refactoring, and documentation restructure · Targets `nhooey/agentelegraph` Rust binary, embedded harness plugins, Nix packaging, and `README.md` / `docs/` · Zero SQLite migrations required; Phase 2 hooks and permissions remain gated behind a live `grok` binary smoke check.

## Decisions needed

| Decision | Recommended default | Blocks | Details in `_1-decisions.md` |
| --- | --- | --- | --- |
| Live `grok` binary hook, plugin, title, and permission schemas | Verify all 6 empirical checks against an installed `grok` binary before implementing Phase 2 | `live-grok-binary-smoke-gate` | [Live grok binary schema verification](_1-decisions.md#live-grok-binary-schema-verification) |
| Nix packaging for `plugins/grok/` | Emit `packages.<system>.grok-plugin` directly in `flake.nix` via `pkgs.runCommand` until `agent-plugins-nix` adds `grokPlugin` | `grok-nix-permissions-packaging-and-e2e` | [Nix plugin packaging for Grok](_1-decisions.md#nix-plugin-packaging-for-grok) |
| CLI flag name for Grok Build Desktop ("Agents Window") in `agentelegraph setup` | `--clients agents-window` with `grok-desktop` value alias, merging `~/.cursor/mcp.json` | `agents-window-desktop-setup` | [Agents Window setup target naming and shared config](_1-decisions.md#agents-window-setup-target-naming-and-shared-config) |

## Desired state

- Setup, launch, credential lookup, and lifecycle hook modules treat harnesses and JSON MCP desktop apps via data-driven tables and `HarnessAdapter` methods with zero hardcoded harness counts or vendor-specific positional parameters.
- `agentelegraph` supports xAI's Grok Build CLI (`grok`) end to end across `setup`, `launch`, `mcp-proxy`, locked `$XDG_STATE_HOME/agentelegraph/grok/` credential storage, headless `wake_command` (`grok -p`), and smoke-verified lifecycle hooks, title parity (`summary.json`), Nix permissions, and E2E suites.
- `agentelegraph setup` non-destructively wires Agents Window (`~/.cursor/mcp.json`) alongside existing desktop targets while refusing to touch `/nix/store` symlinks.
- `README.md` and `docs/harnesses.md` explain why to use `agentelegraph`, group every supported and out-of-boundary client by vendor and CLI versus Desktop surface, and spell out cross-machine Tailscale/WireGuard/SSH networking and idle-wakeup boundaries without contradiction.

### Check

- Behavior-preserving prefactoring commits keep the full existing `cargo test` and `nix flake check` suites green before any xAI feature code lands.
- Unit and integration tests verify `Harness::Grok`, `SetupClient::AgentsWindow`, `GROK_SESSION_ID` launch scrubbing and CLI credential lookup, and (post-gate) Grok hook payload parsing, `summary.json` title parity, and `nix/harness-permissions.nix` outputs.
- `README.md`, `docs/harnesses.md`, `docs/multi-bot-workflows.md`, and `skills/agentelegraph/SKILL.md` agree on every client row, CLI flag, transport, idle-wakeup status, and Tailscale boundary, and `nix flake check` passes cleanly.

## Scope boundaries

### Non-Goals

- **Autonomous zero-LLM idle `listen` wakeup for Grok Build CLI or Agents Window:** upstream xAI exposes no MCP Channels, background-always MCP tool execution, in-process `promptAsync` plugin API, or local TUI/desktop IPC push endpoint; tracked as an upstream capability boundary rather than a blocked leaf inside this plan.
- **Grok Bot (`grok.com/product/bot`) and `ChatGPT.app` remote HTTPS MCP:** both run outside the local loopback/private-VPN perimeter and require built-in HTTPS/TLS and remote authentication, which remain outside `agentelegraph`'s local-broker architecture.
- **External multiplexer or storage plugin wire runtimes:** owned by [06 Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [07 Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md), and [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- **Packaging `grok` itself in `nixpkgs`:** `grok` is distributed via xAI's official installer and `@xai-official/grok`; `agentelegraph-live-test` keeps `grok` opt-in via `--agents` until an official `nixpkgs` derivation exists.

### Rabbit Holes

> [!WARNING]
> Do not implement Phase 2 Grok hooks or `nix/harness-permissions.nix` rules from unverified secondary docs before clearing `live-grok-binary-smoke-gate`; hook stdin casing, `updatedInput` envelope shape, and `[permission]` TOML keys differ across third-party summaries.
> Do not add `toml_edit` to `Cargo.toml` in Phase 1 if `plugins/grok/` auto-loads cleanly from `~/.grok/plugins/agentelegraph/`; pull `toml_edit` in only when the smoke gate proves `~/.grok/config.toml` registration is required.
> Do not hardcode keystroke injection or UI scripting to simulate idle `listen` wakeups in Agents Window or `grok`; keep idle wakeup strictly protocol- and API-driven.

## Architecture and domains

```mermaid
flowchart LR
  P1["01 Data-driven setup"] --> G1["02 Grok CLI MVP"]
  P2["02 Harness & credential seams"] --> G1
  P1 --> G2["02 Agents Window setup"]
  G1 --> D1["03 README & harness docs"]
  G2 --> D1
  G1 --> GATE["04 Live grok smoke gate"]
  P2 --> H1["04 Shared lifecycle hook helpers"]
  GATE --> H2["04 Grok hooks & title parity"]
  H1 --> H2
  H2 --> H3["04 Grok Nix permissions & E2E"]
```

| Domain | Owns | Overview |
| --- | --- | --- |
| 01 Prefactoring | Behavior-preserving setup registry, `HarnessAdapter`, launch scrubbing/pre-reg, and credential store generalizations | [01 Prefactoring](01%20Prefactoring/_0-overview.md) |
| 02 xAI Grok MVP and Agents Window | Day-1 `Harness::Grok` adapter, `plugins/grok/` bundle, `launch`/`setup`/`wake_command`, and Agents Window `~/.cursor/mcp.json` setup | [02 xAI Grok MVP and Agents Window](02%20xAI%20Grok%20MVP%20and%20Agents%20Window/_0-overview.md) |
| 03 README and harness documentation | Restructured `README.md` value proposition, vendor-grouped CLI/Desktop matrix, explicit boundaries, and aligned `docs/harnesses.md` | [01 Restructure README and vendor harness matrix](03%20README%20and%20harness%20documentation/01%20Restructure%20README%20and%20vendor%20harness%20matrix.md) |
| 04 Grok hooks and permissions | Live `grok` binary smoke gate, shared lifecycle hook extraction, `src/hooks/grok/` (`summary.json` title parity + 6-tool patching), Nix permissions/packaging, and E2E | [04 Grok hooks and permissions](04%20Grok%20hooks%20and%20permissions/_0-overview.md) |

- **Settled ADRs, reuse-ladder verification, and open decisions:** [`_1-decisions.md`](_1-decisions.md)
