---
state: approved
needs:
  - runtime-correctness-and-safety-goal
  - cli-config-proxy-and-hooks-fixes-goal
  - config-surface-and-nix-single-source-collapse-goal
  - go-and-opencode-deep-simplification-goal
  - e2e-repair-test-coverage-and-documentation-goal
---

# Hardening, simplification, and single-source cleanup

Eliminate post-`v0.7.0` production, security, archive, proxy, hook, and E2E defects while collapsing phantom plugin scaffolding, duplicated Nix validators, redundant stateful MCP clients, and dead Go code into single-source boundaries.
Every fix preserves pure-Go `CGO_ENABLED=0` packaging, offline `nix flake check`, and the flat `<= 4,900 B` six-tool MCP catalog budget.

| Surface | Before | After |
| --- | --- | --- |
| Runtime & security | Non-CSI wrap hang, cross-peer ack forgery, archive TOCTOU loss, EventLog deadlock | Fail-closed origin checks, locked archive sweeps, bounded wrap/wake/session lifecycles |
| Config & Nix modules | Phantom `plugins.*` tree, `peer.url`, 17 serializers, 510 LOC regex checks | Top-level `multiplexer.*`, `leaf_url`-only peers, recursive serializer, build-time `config check` |
| System config visibility | Nix service config passed only to `serve`, invisible to CLI/hooks/proxy | Shared Nix system YAML installed for CLI/hooks/proxy while preserving sparse user overrides |
| Clients & storage internals | Custom MCP clients in `push-bridge` and OpenCode, triple codecs, dead symbols | Stateless `POST /messages/wait` clients, unified codec and `internal/mux`, zero dead code |
| E2E, tests, & docs | Broken `live-test`/`mux-e2e`, unwired OpenCode tests, contradictory docs | Passing E2E drivers, `node --test` and `tsOmitTags` in flake checks, accurate docs |

**Scope:** Reliability hardening and simplification · Target `nhooey/agentelegraph` (`master` post-`#328`) · Constraint: zero storage schema migrations, zero external plugin runtime additions, offline `nix flake check` green on every PR.

## Desired state

- **Fail-closed runtime and durable storage:** Terminal wrapping terminates on arbitrary `\x1b` sequences, federated receipts and acks reject cross-peer origin forgery, archive sweeps preserve concurrent mutations and recover from crash-torn manifests, `WakeRunner` preserves single-flight and scrubbed environments, and daemon shutdown drains `fedEngine`, `McpSessionManager`, and `EventLog` sinks cleanly without deadlocks or leaks.
- **Working CLI, proxy, hooks, and setup surfaces:** `logging.level` configures `slog`, `archive` expands `~/`, `DisplayFormatFromConfig` honors empty-string overrides, `mcp-proxy` recovers SSE channels and preserves session metadata across reconnects, `internal/mux` unifies title synchronization across `launch`, `hooks`, and `session-title`, and `setup` preserves TOML comments while forwarding endpoint flags cleanly.
- **Single-source config and Nix modules:** The phantom `plugins.*` config tree, `--storage-backend`, `docs/plugin-protocol.md`, and `federation.peers.<id>.url` are removed in favor of top-level `multiplexer.{sync_title,fallback}` and required `leaf_url`, Nix modules serialize recursively and validate via `agentelegraph config check --system-config`, shared system config reaches CLI/hooks/proxy without clobbering user config, and Nix packaging uses one version stamp plus split `buildSrc`/`checkSrc`.
- **Lean Go and OpenCode internals:** `internal/pushbridge` and `plugins/opencode` wait over stateless `POST /messages/wait` instead of custom MCP clients, dead Go code (`DomainEvent`, `ImportState`, `ClaimDue*Alerts`, retired SQLite errors, test-only drivers, zero-caller helpers) is removed, and storage mutations, `MessageRecord` codecs, and `TieredStore` pass-throughs are consolidated.
- **Trustworthy E2E drivers, coverage, and documentation:** `agentelegraph-live-test` and `agentelegraph-mux-e2e` pass authenticated checks cleanly, dead shell fixtures and inline test scripts are removed or extracted, `plugins/opencode/agentelegraph.test.ts` and `tsOmitTags` run inside `nix flake check`, flaky short timeouts are hardened, and `README.md`, `SKILL.md`, `docs/`, and `internal/workarounds/spec.go` match implemented behavior.

### Check

- `nix fmt` produces zero diffs and `nix flake check` passes all Go race, `notsnet`, `tsOmitTags`, conformance, `golangci-lint`, OpenCode `node --test`, shellcheck, plugin-wiring, harness-permission, and Nix module build-time `config check` derivations.
- `agentelegraph config check` rejects removed `plugins.*` and `federation.peers.<id>.url` keys while accepting `multiplexer.{sync_title,fallback}` and `leaf_url`-only peers.
- `go test -race ./...` passes targeted regression tests for wrap escapes, cross-peer forgery, archive TOCTOU/crash recovery, `WakeRunner` races, daemon/EventLog shutdown, `mcp-proxy` SSE recovery, `internal/mux`, TOML comment preservation, and `internal/pushbridge`.

## Scope boundaries

### Non-Goals

- **Storage format v2 migrations:** Retain `bbolt` `format_version: 1` and monthly `YYYY-MM.ndjson.zst` archive layout without breaking on-disk compatibility.
- **Native Antigravity CLI push transport:** Upstream `agy` push capabilities remain tracked mechanically by `check-agy-workarounds` rather than speculative protocol adapters.
- **New coding harness integrations or external plugin runtimes:** Keep all supported harnesses in-process under `internal/core/harness/` and `internal/hooks/`.

### Rabbit Holes

> [!WARNING]
> Do not exceed the flat Draft 2020-12 MCP catalog cap (`<= 4,900 B`, zero `$defs`, `$ref`, `oneOf`, or `anyOf`) when adding `include_archive` to `query`.
> Do not install Home Manager's generated system config over `~/.config/agentelegraph/config.yaml`, or user overrides will become immutable Nix store symlinks; keep the generated file at a separate path pointed to by `AGENTELEGRAPH_SYSTEM_CONFIG`.
> Do not rewrite `internal/storage/bbolt` into a raw disk-only store without preserving differential property-test parity against `InMemoryStore`.

## Architecture and domains

```mermaid
flowchart LR
  subgraph ConfigAndNix["Single-source config & Nix"]
    Schema["config/defaults.yaml + schema.yaml"]
    NixMods["NixOS / Darwin / HM modules"]
    SysCfg["/etc/agentelegraph/config.yaml or AGENTELEGRAPH_SYSTEM_CONFIG"]
    Schema --> NixMods
    NixMods -->|"agentelegraph config check"| Schema
    NixMods --> SysCfg
  end

  subgraph Clients["Thin clients & harnesses"]
    CLI["CLI / hooks / launch (internal/mux)"]
    Proxy["agentelegraph mcp-proxy"]
    Bridge["internal/pushbridge & OpenCode"]
    SysCfg --> CLI
    SysCfg --> Proxy
    SysCfg --> Bridge
  end

  subgraph Broker["Hardened Go broker"]
    HTTP["HTTP / MCP / SSE server"]
    Core["BrokerService / WakeRunner / NATS fed"]
    Store["TieredStore (bbolt + locked archive)"]
    Log["EventLog (file / stdout / NATS)"]
    Proxy --> HTTP
    CLI --> HTTP
    Bridge -->|"POST /messages/wait"| HTTP
    HTTP --> Core
    Core --> Store
    Core --> Log
  end
```

| Domain | Owns | Leaves and contracts |
| --- | --- | --- |
| [01 Runtime correctness and safety](<01 Runtime correctness and safety/_0-overview.md>) | Display wrap, wake/wait/tailnet fixes, federation origin auth and NATS outbox, archive TOCTOU and crash safety, daemon/MCP/EventLog lifecycle | [01 Core broker display and tailnet hardening](<01 Runtime correctness and safety/01 Core broker display and tailnet hardening.md>), [02 Federation security and NATS outbox reliability](<01 Runtime correctness and safety/02 Federation security and NATS outbox reliability.md>), [03 Archive locking crash safety and tiered query hot path](<01 Runtime correctness and safety/03 Archive locking crash safety and tiered query hot path.md>), [04 Daemon lifecycle MCP sessions and EventLog resilience](<01 Runtime correctness and safety/04 Daemon lifecycle MCP sessions and EventLog resilience.md>) |
| [02 CLI, config, proxy, and hooks fixes](<02 CLI, config, proxy, and hooks fixes/_0-overview.md>) | `slog` wiring, `archive` tilde expansion and move, `internal/mux`, `mcp-proxy` and PTY reliability, hook/client state, TOML/plist setup hardening | [01 Logging archive CLI display overrides and unified mux](<02 CLI, config, proxy, and hooks fixes/01 Logging archive CLI display overrides and unified mux.md>), [02 MCP proxy and PTY launch reliability](<02 CLI, config, proxy, and hooks fixes/02 MCP proxy and PTY launch reliability.md>), [03 Hooks state client credentials and setup hardening](<02 CLI, config, proxy, and hooks fixes/03 Hooks state client credentials and setup hardening.md>) |
| [03 Config surface and Nix single-source collapse](<03 Config surface and Nix single-source collapse/_0-overview.md>) | Delete `plugins.*` and `peer.url`, add `multiplexer.*`, collapse Nix serializers and validators, install shared system config, DRY packaging and versioning | [01 Collapse config schema and multiplexer contract](<03 Config surface and Nix single-source collapse/01 Collapse config schema and multiplexer contract.md>), [02 Collapse Nix modules and wire shared system config](<03 Config surface and Nix single-source collapse/02 Collapse Nix modules and wire shared system config.md>), [03 Packaging DRY buildSrc split and single version stamp](<03 Config surface and Nix single-source collapse/03 Packaging DRY buildSrc split and single version stamp.md>) |
| [04 Go and OpenCode deep simplification](<04 Go and OpenCode deep simplification/_0-overview.md>) | Stateless HTTP `wait` for `push-bridge` and OpenCode, OpenCode bug fixes and flake tests, dead Go code removal, storage codec and `TieredStore` consolidation | [01 Push bridge HTTP wait simplification](<04 Go and OpenCode deep simplification/01 Push bridge HTTP wait simplification.md>), [02 OpenCode stateless HTTP wait and flake tests](<04 Go and OpenCode deep simplification/02 OpenCode stateless HTTP wait and flake tests.md>), [03 Core channels and storage dead code removal](<04 Go and OpenCode deep simplification/03 Core channels and storage dead code removal.md>), [04 Storage codec indexing and TieredStore consolidation](<04 Go and OpenCode deep simplification/04 Storage codec indexing and TieredStore consolidation.md>) |
| [05 E2E repair, test coverage, and documentation](<05 E2E repair, test coverage, and documentation/_0-overview.md>) | Repair `live-test` and `mux-e2e`, purge dead fixtures and inline scripts, close test coverage gaps and timeout flakes, reconcile docs and `spec.go` | [01 Repair E2E drivers and clean dead test fixtures](<05 E2E repair, test coverage, and documentation/01 Repair E2E drivers and clean dead test fixtures.md>), [02 Test coverage gaps and flake timeout hardening](<05 E2E repair, test coverage, and documentation/02 Test coverage gaps and flake timeout hardening.md>), [03 Documentation reconciliation and workaround spec cleanup](<05 E2E repair, test coverage, and documentation/03 Documentation reconciliation and workaround spec cleanup.md>) |

- **Settled ADRs, alternatives, and reuse-ladder table:** [`_1-decisions.md`](_1-decisions.md)
