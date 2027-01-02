---
state: implemented
needs:
  - push-bridge-http-wait-simplification
  - opencode-stateless-http-wait-and-flake-tests
  - core-channels-and-storage-dead-code-removal
  - storage-codec-indexing-and-tieredstore-consolidation
---

# Go and OpenCode deep simplification

Eliminates redundant custom Streamable HTTP MCP clients in `push-bridge` and OpenCode, fixes OpenCode plugin defects while wiring its test suite into `nix flake check`, removes dead Go symbols across core/channels/storage, and consolidates duplicated storage mutations, codecs, and `TieredStore` pass-throughs.

## Desired state

- **Stateless HTTP wait clients:** `internal/pushbridge/` and `plugins/opencode/` wait for inbound messages via loopback `POST /messages/wait` rather than bespoke MCP JSON-RPC + SSE clients, bounding `ownershipCache` and surfacing outbox persist errors in `push-bridge` and fixing all OpenCode plugin bugs while running `plugins/opencode/agentelegraph.test.ts` in `nix flake check`.
- **Single-file OpenCode collapse when under threshold:** If removing the MCP client and redundant formatters brings `plugins/opencode/` cleanly under `1,000` LOC, the plugin collapses back to standalone `plugins/opencode/agentelegraph.ts` and drops multi-file helper-directory installer plumbing.
- **Zero dead Go internals:** Unused `core.DomainEvent`, `BboltStore.ImportState`, `ClaimDueUnreadAlerts`, `ClaimDueAckExpiryAlerts`, retired SQLite `ErrCode*`, `HeaderFederationNodeID`, test-only push drivers (`AntigravityMcpChannel`/`LocalEventBridge`), `EvaluateActivitySnapshot`, blank `var _` keepers, and zero-caller helpers are deleted, and `internal/eventlog/sinks_test.go` is split cleanly.
- **Consolidated storage layer:** `InMemoryStore` and `BboltStore` share domain mutation logic without `O(N)` full-state cloning on writes, `bucketFederationIndex` serves `O(1)` envelope lookups (or is removed cleanly), one canonical versioned `MessageRecord` JSON codec serves `core`/`bbolt`/`archive`, and `TieredStore` embeds `storage.BrokerStore` to eliminate 23 pass-through methods.

### Check

- `go test -race ./...` and `nix flake check` (including the wired OpenCode `node --test` derivation and `pgregory.net/rapid` differential storage property suite) pass with zero regressions.
- `golangci-lint run --config .golangci.yml ./...` passes cleanly across all simplified packages.

## Scope boundaries

### Non-Goals

- `internal/mux` extraction, `archive` CLI relocation, `claude-post-*` merging, and `internal/setup/` hardening are owned by [02 CLI, config, proxy, and hooks fixes](<../02 CLI, config, proxy, and hooks fixes/_0-overview.md#desired-state>).
- `tailnet/bridge.go` splice unification is owned by [01 Runtime correctness and safety](<../01 Runtime correctness and safety/_0-overview.md#desired-state>).
- `SecretSource` validation deduplication is owned by [03 Config surface and Nix single-source collapse](<../03 Config surface and Nix single-source collapse/_0-overview.md#desired-state>).

## Leaves

- [01 Push bridge HTTP wait simplification](<01 Push bridge HTTP wait simplification.md>): extract `internal/pushbridge/`, replace custom MCP client with `POST /messages/wait`, surface outbox persist errors, and bound `ownershipCache`.
- [02 OpenCode stateless HTTP wait and flake tests](<02 OpenCode stateless HTTP wait and flake tests.md>): switch OpenCode listener to `POST /messages/wait`, fix plugin defects, collapse to single file if under 1,000 LOC, and wire `agentelegraph.test.ts` into `nix flake check`.
- [03 Core channels and storage dead code removal](<03 Core channels and storage dead code removal.md>): delete `DomainEvent`, `ImportState`, `ClaimDue*Alerts`, retired SQLite errors, `HeaderFederationNodeID`, test-only drivers, `EvaluateActivitySnapshot`, and zero-caller helpers; split `sinks_test.go`.
- [04 Storage codec indexing and TieredStore consolidation](<04 Storage codec indexing and TieredStore consolidation.md>): unify `InMemoryStore`/`BboltStore` mutations without `O(N)` cloning, fix `bucketFederationIndex` usage, unify the 28-field `MessageRecord` codec, and embed `BrokerStore` in `TieredStore`.
