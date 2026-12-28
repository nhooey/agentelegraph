---
state: proposed
needs:
  - go-workspace-and-pure-core-goal
  - sqlite-storage-and-differential-verification-goal
  - broker-runtime-http-and-mcp-server-goal
  - embedded-nats-federation-and-tsnet-goal
  - standardized-append-only-event-log-goal
  - cli-hooks-proxy-and-pty-launch-goal
  - conformance-chaos-testing-and-cutover-goal
---

# Go single-binary rewrite with NATS, tsnet, and event log

Rewrite `agentelegraph` as a single `CGO_ENABLED=0` Go binary embedding `nats-server` (JetStream and Leaf Nodes), opt-in `tailscale.com/tsnet`, the official `modelcontextprotocol/go-sdk`, and pure-Go SQLite while treating the Rust implementation as an executable conformance oracle and reusing all tracked plugins, schemas, migrations, Nix modules, and live harnesses verbatim.
Emit every authoritative broker state transition to a completely downstream-agnostic CloudEvents 1.0 NDJSON append-only event log with UUIDv7 identifiers, RFC 3339 nanosecond UTC timestamps, pinned Draft 2020-12 payload schemas, and structural secret exclusion.

| Before | After |
| --- | --- |
| Custom Rust SQLite `federation_outbox` polling workers, retry/backoff loops, and HTTP `/federation/pull` sweeps manage cross-machine store-and-forward delivery | In-process embedded `nats-server` (`v2.15.4`) with JetStream and Leaf Nodes handles durable store-and-forward queuing, automatic reconnects, relay custody, and subject-scoped peer auth inside the same single binary |
| Cross-machine tailnet setups require an external `tailscaled` daemon, `tailscale serve`, or host WireGuard binds with separate peer identity plumbing | Opt-in embedded `tailscale.com/tsnet` (`v1.106.7`) provides userspace tailnet listeners, `WhoIs` peer identity, and Tailscale Grants while keeping loopback (`127.0.0.1`) and sandboxed `systemd-nspawn` bridges 100% offline when disabled |
| Broker state changes live only as mutable rows in `broker.sqlite3` with no standardized external event stream | Every authoritative state transition emits a self-describing CloudEvents 1.0 NDJSON record (UUIDv7 `id`, RFC 3339 nanosecond UTC `time`, pinned Draft 2020-12 `dataschema`, `include_body: false` default, zero secrets) to zero-coupling rotating `0o600` file, `stdout`, or local JetStream sinks |
| Rust `rmcp` and `rusqlite` own MCP transport, CLI, hooks, `mcp-proxy`, and PTY `launch` | Official `modelcontextprotocol/go-sdk` (`v1.9.1`), pure-Go `modernc.org/sqlite` (`v1.64.0`), `spf13/cobra`, and `creack/pty` deliver full wire, catalog (`<= 4,900 B`), `< 10 ms` hook, migration (`0001`–`0017`), and 6-scenario `systemd-nspawn` chaos parity verified side by side against the Rust oracle |

**Scope:** Full-stack language migration, embedded transport consolidation, and standardized event log · Targets `nhooey/agentelegraph` (`cmd/`, `internal/`, `schemas/events/v1/`, `config/`, `nix/`, `dev/`, `tests/conformance/`, and `tests/nspawn/`) · Hard constraints: single zero-extra-daemon `CGO_ENABLED=0` binary, `< 10 ms` p95 cold-start latency for harness hooks, zero external consumer coupling, zero secrets in logs or `/nix/store`, and explicit human gate before retiring Rust.

## Decisions needed

| Decision | Recommended default | Blocks | Details in `_1-decisions.md` |
| --- | --- | --- | --- |
| Coexistence layout during parity buildout | Root `go.mod` + `cmd/` + `internal/` alongside Rust (`packages.<system>.agentelegraph-go`) until `go-cutover-and-rust-retirement-gate` | `go-workspace-and-pure-core-goal` | [Coexistence layout and cutover strategy](_1-decisions.md#coexistence-layout-and-cutover-strategy) |
| Embedded `tsnet` build-tag and binary-size strategy | Compile `tsnet` into the default binary with `ts_omit_*` pruning and `tailscale.enabled: false` runtime opt-in, plus a `-tags notsnet` `agentelegraph-slim` package | `opt-in-embedded-tsnet-transport-and-tailscale-grants` | [Embedded tsnet build tags and binary size](_1-decisions.md#embedded-tsnet-build-tags-and-binary-size) |
| Local inbox and relational query persistence | Retain pure-Go SQLite (`modernc.org/sqlite`) for local relational queries and `0001`–`0017` `broker.sqlite3` compatibility while NATS JetStream handles federation and event streaming | `sqlite-storage-and-differential-verification-goal` | [Local SQLite query store versus JetStream KV](_1-decisions.md#local-sqlite-query-store-versus-jetstream-kv) |
| Federation cutover versus HTTP `/federation/ingest` shim | Cut federation over cleanly to embedded NATS JetStream Leaf Nodes with read-only `GET /federation/status` telemetry and transport-parameterized `tests/nspawn/federation_chaos.py` | `embedded-nats-jetstream-leaf-node-federation-engine` | [Federation wire cutover versus mixed HTTP bridge](_1-decisions.md#federation-wire-cutover-versus-mixed-http-bridge) |
| Default `event_log.include_body` redaction setting | Default `event_log.include_body: false` (emitting `body_bytes` and `body_sha256` metadata) with explicit opt-in `true` for raw bodies | `cloudevents-schema-catalog-and-redaction-invariants` | [Event log default body redaction](_1-decisions.md#event-log-default-body-redaction) |

## Desired state

- A single `CGO_ENABLED=0` Go `agentelegraph` binary compiles cleanly via `pkgs.buildGoModule` for Darwin (`aarch64-darwin`) and Linux (`aarch64-linux`, `x86_64-linux`), reusing tracked `config/defaults.yaml`, `config/schema.yaml`, `migrations/0001`–`0017`, `plugins/{antigravity,claude,codex,grok,opencode}`, `skills/agentelegraph/SKILL.md`, and `nix/modules/*` verbatim.
- `internal/core/` preserves an immutable, expression-oriented pure functional core (`BrokerState`, `PolicyConfig`, `NodeId`/`PeerAddress`/`EnvelopeId`, `Query`, `Alerts`, `DisplayIR`, and `[]DomainEvent` emission) with errors as values and zero I/O, backed by `InMemoryStore` and `modernc.org/sqlite` `SqliteStore` verified in lockstep by `pgregory.net/rapid` stateful differential property tests.
- The official `modelcontextprotocol/go-sdk` serves Streamable HTTP MCP exposing the exact 6-tool flat Draft 2020-12 catalog (`register`, `query`, `send`, `revoke`, `wait`, `ack`, zero `$defs`/`$ref`/`oneOf`/`anyOf`, matching `src/protocol/snapshots/agentelegraph__protocol__mcp__tests__mcp_tool_catalog.snap` within `<= 4,900 B`), paired with SQLite-backed `Mcp-Session-Id` restoration and full REST endpoint parity (`/healthz`, `/query`, `/sessions/register`, `/messages/*`, `/waiters/cancel`).
- Embedded in-process `nats-server` (`v2.15.4`, JetStream + Leaf Nodes + `InProcessServer`) provides store-and-forward `session@node` federation, relay custody across disjoint sleep windows, guaranteed local pre-handoff `revoke`, post-handoff remote `revoke` tombstones, reverse `delivery_receipt` and `ack` sync, per-peer credential and subject-prefix anti-spoofing, and permanent `403` policy dead-lettering with zero external broker daemon and zero network ports opened when `federation.mode: disabled`.
- Opt-in embedded `tailscale.com/tsnet` (`v1.106.7`, default `tailscale.enabled: false`) exposes tailnet HTTP/MCP and `WhoIs`/Tailscale Grants-authenticated NATS LeafNode listeners and dialers while keeping loopback (`127.0.0.1`) and sandboxed NixOS `systemd-nspawn` bridges 100% offline with zero Tailscale control-plane contact.
- A standardized, completely downstream-agnostic append-only CloudEvents 1.0 NDJSON event log emits every authoritative broker transition (`session.*`, `message.*`, `ack.*`, `alert.*`, `awareness.*`, `policy.denied`, `federation.*`) with UUIDv7 `id`, RFC 3339 nanosecond UTC `time`, pinned Draft 2020-12 `dataschema` under `schemas/events/v1/`, structural secret exclusion, and zero-coupling sinks (rotating `0o600` NDJSON file, `stdout`, and optional local JetStream stream).
- Native Go CLI subcommands, all 12 harness hooks (`< 10 ms` p95 cold-start latency via lazy daemon initialization), `mcp-proxy`, PTY `launch` (`creack/pty`), and `push-bridge` pass dual-binary black-box conformance against the Rust oracle, `mux-integration-test`, `integration-test`, and all six scenarios of `legacyPackages.<linux-system>.tests.federation-nspawn-go` before `go-cutover-and-rust-retirement-gate` authorizes retiring Rust.

### Check

- `go test -race ./...`, `golangci-lint run`, and `nix flake check` pass cleanly across Darwin and Linux with `CGO_ENABLED=0`.
- `tests/conformance/` executes identically against both `packages.<system>.agentelegraph` (Rust) and `packages.<system>.agentelegraph-go` (Go), proving byte-compatible MCP tool catalog, HTTP/CLI wire responses, display IR renderings, policy denials, and Rust→Go `broker.sqlite3` upgrade compatibility.
- Hook cold-start latency benchmark verifies `agentelegraph hook` invocations complete in `< 10 ms` p95 without initializing `nats-server`, `tsnet`, or SQLite.
- Event-log verification tests validate every emitted event type against Draft 2020-12 `schemas/events/v1/*.schema.json`, prove idempotent out-of-order replay by UUIDv7 `id` and `time`, verify `0o600` file permissions across rotations, and pass adversarial secret-canary zero-leakage checks.
- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn-go` (and `mux-integration-test` plus `integration-test`) passes all six kernel fault-injection scenarios inside the pure offline Nix sandbox before `go-cutover-and-rust-retirement-gate` is approved.

## Scope boundaries

### Non-Goals

- **External stdio JSON-RPC storage or multiplexer plugins:** Owned by [06 Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [07 Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md), and [08 Storage plugins](../08%20Storage%20plugins/_0-overview.md).
- **Downstream database ingesters, query engines, or consumer-specific schemas:** The Go binary, config, and event schemas remain strictly downstream-agnostic with zero awareness of any specific external database, collector, or analytics engine.
- **Cross-node `to_filter` presence gossip, multi-home session migration, or per-origin Ed25519 envelope signatures:** Deferred to follow-on federation plans beyond Plan 17 parity.
- **Upstream-gated native Antigravity push channel delivery or Grok Phase 2 hooks:** Owned by [11 Programmatic and low-turn messaging](../11%20Programmatic%20and%20low-turn%20messaging/_0-overview.md) and [15 xAI Grok support and README restructure](../15%20xAI%20Grok%20support%20and%20README%20restructure/_0-overview.md).
- **Multi-node `headscale` or live Tailscale control-plane CI:** Sandboxed `systemd-nspawn` chaos tests run strictly offline on an isolated bridge; live tailnet tests run opt-in against an operator-supplied `tsnet` control plane.

### Rabbit Holes

> [!WARNING]
> Do not let short-lived CLI or `agentelegraph hook` invocations initialize embedded `nats-server`, `tsnet`, or SQLite at startup; lazy daemon wiring is mandatory to hold `< 10 ms` hook latency and keep `PreToolUse`/`PostToolUse` paths instantaneous.
> Do not rely on `modelcontextprotocol/go-sdk`'s default generic `mcp.AddTool` reflection for the 6 broker tools without explicit flat schema construction, or `$defs`/`$ref`/`anyOf` bloat will break the compact `<= 4,900 B` MCP catalog contract.
> Do not rely on `nats-server`'s `RemoteLeafOpts` exposing a custom dialer or `server.Options` accepting a custom `net.Listener` (neither exists in `v2.15.4`), and do not fork `nats-server`; bridge `tsnet.Server.Listen` and `tsnet.Server.Dial` via an ephemeral `127.0.0.1:0` loopback splice guarded by `LocalClient.WhoIs` and Tailscale Grants.
> Do not modify shared `config/defaults.yaml` or `config/schema.yaml` with Go-only keys before Rust retirement, or Rust's `#[serde(deny_unknown_fields)]` and `shipped_schema_yaml_matches_generated_schema` will immediately break `cargo test` and `nix flake check`; keep Go-only keys in `config/go-extensions.{yaml,schema.yaml}` until `07/04`.
> Do not let log-rotation helpers create `0o755` parent directories, preserve loose permissions from pre-existing files, or serialize `session_secret`, bearer tokens, or peer credentials into event payloads; enforce `0o700` parent directories, `0o600` files across every rotation, and compile-time plus canary-tested secret exclusion.
> Do not retire Rust code or break `packages.<system>.agentelegraph` before `go-cutover-and-rust-retirement-gate` passes all dual-binary wire conformance, `rapid` differential storage, `< 10 ms` hook latency, and 6-scenario `systemd-nspawn` chaos checks.

## Architecture and domains

```mermaid
flowchart LR
  D1["01 Go workspace & pure core"] --> D2["02 SQLite & rapid diff tests"]
  D1 --> D5["05 Append-only event log"]
  D2 --> D3["03 Broker HTTP & MCP server"]
  D2 --> D7["07 Conformance chaos & cutover"]
  D5 --> D3
  D3 --> D4["04 Embedded NATS & tsnet"]
  D5 --> D4
  D3 --> D6["06 CLI hooks proxy & PTY"]
  D4 --> D7
  D5 --> D7
  D6 --> D7
```

| Domain | Owns | Overview |
| --- | --- | --- |
| 01 Go workspace and pure core | Root `go.mod`, `nix/go.nix`, `dev/checks/go.nix`, layered YAML/schema config loader, immutable `internal/core/` state/policy/query/alerts/display IR | [01 Go workspace and pure core](01%20Go%20workspace%20and%20pure%20core/_0-overview.md) |
| 02 SQLite storage and differential verification | Pure-Go `modernc.org/sqlite` store reading/migrating `0001`–`0017`, `InMemoryStore`, and `pgregory.net/rapid` lockstep differential tests with restarts | [02 SQLite storage and differential verification](02%20SQLite%20storage%20and%20differential%20verification/_0-overview.md) |
| 03 Broker runtime HTTP and MCP server | `BrokerService`, `WakeupHub`, `PushChannelRegistry`, `WakeRunner`, `AlertSweeper`, stdlib `net/http` REST routes, and official `go-sdk` compact 6-tool Streamable HTTP MCP server | [03 Broker runtime HTTP and MCP server](03%20Broker%20runtime%20HTTP%20and%20MCP%20server/_0-overview.md) |
| 04 Embedded NATS federation and tsnet | In-process `nats-server` JetStream + Leaf Nodes replacing custom outbox/retry/relay-pull loops, plus opt-in `tailscale.com/tsnet` listeners, dialers, `WhoIs`, and Tailscale Grants | [04 Embedded NATS federation and tsnet](04%20Embedded%20NATS%20federation%20and%20tsnet/_0-overview.md) |
| 05 Standardized append-only event log | Downstream-agnostic CloudEvents 1.0 NDJSON envelope, Draft 2020-12 `schemas/events/v1/`, UUIDv7 + RFC 3339ns timestamps, structural secret redaction, and rotating `0o600` file / `stdout` / JetStream sinks | [05 Standardized append-only event log](05%20Standardized%20append-only%20event%20log/_0-overview.md) |
| 06 CLI hooks proxy and PTY launch | `spf13/cobra` subcommands, `< 10 ms` lazy Claude/Antigravity/Codex hooks, `mcp-proxy` reconnect proxy, `creack/pty` `launch`, `setup`, and `push-bridge` | [06 CLI hooks proxy and PTY launch](06%20CLI%20hooks%20proxy%20and%20PTY%20launch/_0-overview.md) |
| 07 Conformance chaos testing and cutover | Dual-binary Rust-vs-Go wire conformance oracle, Nix module extensions, 6-scenario OrbStack `systemd-nspawn` chaos run, live mux/agent harnesses, human cutover gate, and Rust retirement | [07 Conformance chaos testing and cutover](07%20Conformance%20chaos%20testing%20and%20cutover/_0-overview.md) |

- **Settled ADRs, open decision trade-offs, and reuse-ladder verification:** [`_1-decisions.md`](_1-decisions.md)
