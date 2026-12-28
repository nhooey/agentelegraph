# Decisions — Go single-binary rewrite with NATS, tsnet, and event log

## Reuse and dependency verification

Every non-trivial Go sub-capability was live-verified against official package registries, GitHub releases, licenses, and exported API signatures on `2026-12-28`.

| Sub-capability | Tier | Pinned library / tool (License) | Verified public API entry point |
| --- | --- | --- | --- |
| Embedded NATS broker, JetStream, and Leaf Nodes | 4 | `github.com/nats-io/nats-server/v2` `v2.15.4` (Apache-2.0) | `server.NewServer`, `server.Options` (`DontListen`, `JetStream`, `StoreDir`, `JetStreamDomain`, `LeafNodeOpts`, `RemoteLeafOpts`), `(*server.Server).InProcessConn`, `(*server.Server).ReadyForConnections`, `(*server.Server).Shutdown` |
| In-process NATS & modern JetStream client | 4 | `github.com/nats-io/nats.go` `v1.56.0` (Apache-2.0) | `nats.Connect("", nats.InProcessServer(ns))`, `jetstream.New`, `CreateOrUpdateStream`, `StreamConfig` (`Sources`, `Duplicates`), `StreamSource`, `ExternalStream`, `Publish`, `jetstream.WithMsgID`, `DeleteMsg`, `CreateOrUpdateConsumer`, `Msg.Ack`, `Msg.Term` |
| Opt-in embedded userspace Tailscale networking & Grants | 4 | `tailscale.com` (`tailscale.com/tsnet`, `tailscale.com/feature/featuretags`) `v1.106.7` (BSD-3-Clause) | `tsnet.Server` (`Hostname`, `Dir`, `AuthKey`, `Ephemeral`, `ControlURL`), `(*tsnet.Server).Up`, `Listen`, `ListenTLS`, `Dial`, `LocalClient`, `(*local.Client).WhoIs`, `tailcfg.PeerCapMap` (`WhoIsResponse.CapMap`), `-tags ts_omit_*` |
| Official Streamable HTTP & stdio MCP SDK | 4 | `github.com/modelcontextprotocol/go-sdk` `v1.9.1` (MIT) | `mcp.NewServer`, `(*mcp.Server).AddTool` (explicit flat `Tool.InputSchema`), `(*mcp.Server).Connect`, `mcp.StreamableServerTransport` (`SessionID`, `ServeHTTP`), `mcp.NewStreamableHTTPHandler`, `mcp.StreamableHTTPOptions`, `mcp.StdioTransport` |
| Pure-Go WAL SQLite with `0001`–`0017` schema parity | 4 | `modernc.org/sqlite` `v1.64.0` (BSD-3-Clause) | `database/sql.Open("sqlite", "file:...?_pragma=journal_mode(WAL)&_pragma=busy_timeout(...)&_pragma=synchronous(...)&_txlock=immediate")`, `(*sql.DB).SetMaxOpenConns(1)`, `(*sql.DB).BeginTx` |
| Property-based stateful differential testing | 4 | `pgregory.net/rapid` `v1.3.0` (MPL-2.0) | `rapid.Check`, `rapid.Make`, `rapid.Repeat`, `rapid.StateMachine`, `rapid.T` deterministic shrinking |
| Unix PTY allocation and terminal raw mode | 4 | `github.com/creack/pty` `v1.1.24` (MIT) + `golang.org/x/term` `v0.49.0` (BSD-3-Clause) | `pty.Start`, `pty.StartWithSize`, `pty.InheritSize`, `term.MakeRaw`, `term.Restore`, `term.GetSize`, `term.IsTerminal` |
| Time-ordered RFC 9562 UUIDv7 generation | 4 | `github.com/google/uuid` `v1.6.0` (BSD-3-Clause) | `uuid.NewV7`, `uuid.NewV7FromReader` |
| CLI subcommand tree and flag parsing | 4 | `github.com/spf13/cobra` `v1.10.2` (Apache-2.0) | `cobra.Command`, `PersistentFlags`, `MarkFlagsMutuallyExclusive`, `MarkFlagsRequiredTogether`, `ExactArgs` |
| Strict YAML parsing and Draft 2020-12 JSON Schema validation | 4 | `go.yaml.in/yaml/v3` `v3.0.6` (Apache-2.0 / MIT) + `github.com/santhosh-tekuri/jsonschema/v6` `v6.0.3` (Apache-2.0) | `yaml.Unmarshal`, `yaml.Node`, `jsonschema.NewCompiler`, `(*Compiler).AddResource`, `(*Compiler).Compile`, `(*Schema).Validate` |
| Flat `*`/`?` glob matching across `/` (matching Rust `wildmatch 2`) | 4 | `github.com/gobwas/glob` `v1.1.0` (MIT) | `glob.Compile(pattern) (*glob.Pattern, error)` (omitting separator so `*` matches `/`), `(*glob.Pattern).Match(string) bool` |
| Unicode grapheme width for box-framed Display IR | 4 | `github.com/rivo/uniseg` `v0.4.7` (MIT) | `uniseg.StringWidth`, `uniseg.NewGraphemes` |
| HTTP server routing, JSON, constant-time secret compare, and static asset embedding | 1 | Go standard library (`net/http`, `encoding/json`, `crypto/subtle`, `crypto/sha256`, `embed`, `log/slog`) | `http.NewServeMux` (Go 1.22+ method+path patterns), `http.MaxBytesReader`, `subtle.ConstantTimeCompare`, `//go:embed`, `slog.NewJSONHandler` |
| CloudEvents 1.0 NDJSON serialization & `0o600` rotating file sink | 1 / 5 | Stdlib `encoding/json` + `os.OpenFile` (`0o600`) validated by `santhosh-tekuri/jsonschema/v6` (`v6.0.3`) | Typed `CloudEvent` struct serialized via `json.Marshal`, validated in tests against CloudEvents 1.0 & `schemas/events/v1/*.schema.json`; `0o600` atomic file rotator |
| Nix Go packaging, static checks, and sandboxed container chaos | 1 / 2 | `nixpkgs` (`pkgs.buildGoModule`, `pkgs.golangci-lint`, `pkgs.govulncheck`, `pkgs.testers.runNixOSTest`) + existing `nix/modules/*`, `nix/nspawn/federation-nodes.nix`, `tests/nspawn/federation_chaos.py` | `pkgs.buildGoModule` (`env.CGO_ENABLED = 0`), `pkgs.testers.runNixOSTest { containers = { ... }; testScript = builtins.readFile ...; }` |

### Explicit compromise disclosures

- **Intentional Go choice over the default Rust systems role (`design-hygiene` `language-choice.md`):** Rust remains the default role for standalone systems binaries, but the two core distributed subsystems motivating Plan 18—embeddable in-process `nats-server` (`v2.15.4` with JetStream and Leaf Nodes) and embeddable userspace `tailscale.com/tsnet` (`v1.106.7` with `WhoIs` and Grants)—are first-class native Go libraries with no official Rust equivalents.
  The Go codebase preserves `design-hygiene`'s pure-core/thin-shell discipline by confining all domain rules, state transitions, policy evaluation, query projection, display IR, and event construction to pure functions with value errors in `internal/core/`.
- **Loopback splice bridge for `nats-server` Leaf Nodes over `tsnet` (no `nats-server` fork):** Live `pkg.go.dev` verification confirmed that `nats-server/v2/server` `v2.15.4` exposes neither a custom `net.Listener` on `server.Options` nor a custom `NetDial` callback on `RemoteLeafOpts`.
  Rather than forking `nats-server`, `internal/tailnet/` binds `nats-server`'s `LeafNodeOpts` strictly to `127.0.0.1:0` (ephemeral loopback), authenticates inbound `tsnet.Server.Listen` connections via `LocalClient.WhoIs` + `PeerCapMap` before splicing, and fronts outbound tailnet remotes with a ~40-line supervised `127.0.0.1:0` loopback TCP forwarder calling `tsnet.Server.Dial`.
  This compromise is ephemeral behind the `TailnetProvider` interface and can be deleted if upstream `nats-server` adds custom listener/dialer hooks.
- **Thin SQLite `McpSessionManager` over public `mcp.StreamableServerTransport` (`modelcontextprotocol/go-sdk#148`):** Live verification confirmed `modelcontextprotocol/go-sdk` `v1.9.1`'s `StreamableHTTPHandler` holds sessions in a private in-memory map and returns HTTP `404` for persisted `Mcp-Session-Id` values after a broker restart.
  Rather than forking the SDK or breaking direct HTTP clients, `internal/server/mcp_sessions.go` wraps the SDK's public `mcp.StreamableServerTransport{SessionID: sid}` and `(*mcp.Server).Connect` with a thin SQLite-backed session registry over the existing `mcp_sessions` table, paired with a retirement canary watching upstream `modelcontextprotocol/go-sdk#148`.
- **Minimal stdlib CloudEvents 1.0 serializer over `github.com/cloudevents/sdk-go/v2`:** Live research verified `github.com/cloudevents/sdk-go/v2` (`v2.16.2`, Apache-2.0) pulls in HTTP transport, protocol bindings, and `go.uber.org/zap` dependencies designed for HTTP webhook servers rather than lightweight append-only NDJSON emission.
  Using a typed stdlib `encoding/json` CloudEvents 1.0 envelope struct (`~45` lines) validated against the official CloudEvents 1.0 JSON Schema and `schemas/events/v1/*.schema.json` via `santhosh-tekuri/jsonschema/v6` in tests avoids dependency bloat and protects the `< 10 ms` hook startup budget while staying 100% spec-compliant.
- **Explicit `0o700`/`0o600` rotating NDJSON file writer over `gopkg.in/natefinch/lumberjack.v2`:** Live verification of `lumberjack.go` (`v2.2.1`, MIT) confirmed it creates new log files with `0o600`, but creates parent directories with world-readable `0o755` (`os.MkdirAll(..., 0755)`), exposes no configurable `FileMode` or `DirMode` options, and preserves looser permissions from pre-existing files across rotation rather than tightening them to `0o600`.
  Writing a small (~80-line) atomic size/count rotator that enforces `0o700` parent directories and `0o600` files on open and across every rotation guarantees event logs never become group- or world-readable, verified by permission-mode tests.
- **Transport-probe decoupling in `tests/nspawn/federation_chaos.py`:** Plan 17's `tests/nspawn/federation_chaos.py` peeks directly into SQLite `federation_outbox` (`read_outbox_rows`), filters `nft bridge` on port `7337`, and sends raw HTTP requests to `/federation/ingest`.
  Decoupling those three probe helpers to read black-box federation status (`GET /federation/status`), filter the active federation port (`7422` for NATS LeafNode), and probe NATS peer spoofing preserves all six fault-injection scenarios verbatim without resurrecting dead SQLite outbox tables in Go.

## Coexistence layout and cutover strategy

- **Status:** Open (blocks `go-workspace-and-pure-core-goal`).
- **Recommended default:** Place `go.mod`, `cmd/agentelegraph/`, and `internal/` at the repository root alongside existing `Cargo.toml` and `src/`, expose `packages.<system>.agentelegraph-go` and `legacyPackages.<linux-system>.tests.federation-nspawn-go` alongside the Rust outputs, embed tracked `config/`, `migrations/`, and `skills/` directly via Go `//go:embed`, isolate Go-only config extensions (`event_log`, `federation.nats`, `federation.peers.<node>.leaf_url`, `tailscale`) in a tracked coexistence overlay (`config/go-extensions.yaml` + `config/go-extensions.schema.yaml`) merged by `internal/config/`, run black-box dual-binary conformance against both binaries, and fold the overlay into `config/{defaults,schema}.yaml` when retiring Rust after `go-cutover-and-rust-retirement-gate` is approved.
- **Drivers:** Go `//go:embed` prohibits `..` parent paths, so a root `go.mod` embeds `config/defaults.yaml`, `config/schema.yaml`, `migrations/*.sql`, and `skills/agentelegraph/SKILL.md` verbatim with zero copy scripts; meanwhile, Rust's `AppConfig` enforces `#[serde(deny_unknown_fields)]` and `shipped_schema_yaml_matches_generated_schema`, so isolating Go-only config keys in `config/go-extensions.{yaml,schema.yaml}` keeps Rust `cargo test`, `packages.<system>.agentelegraph`, and `nix flake check` green throughout coexistence.

### Alternatives Considered

- **Nested `go/` subdirectory with its own `go.mod`:** Rejected as default because `//go:embed` cannot traverse `../config/` or `../migrations/`, forcing file copies or Nix-only symlinks that break plain `go test ./...`.
- **Separate repository for the Go rewrite:** Rejected because it splits shared `config/`, `migrations/`, `plugins/`, `nix/modules/`, `docs/`, and `tests/nspawn/` across two repos and prevents atomic dual-binary conformance in one `nix flake check`.
- **Immediate in-place deletion of Rust `src/`:** Rejected because it destroys the working broker and executable conformance oracle before Go achieves parity across MCP, hooks, PTY launch, and 6-scenario `systemd-nspawn` chaos tests.

## Embedded tsnet build tags and binary size

- **Status:** Open (blocks `opt-in-embedded-tsnet-transport-and-tailscale-grants`).
- **Recommended default:** Compile `tailscale.com/tsnet` (`v1.106.7`) into the default `agentelegraph` binary pruned with Tailscale's upstream `ts_omit_*` feature tags (`ts_omit_ssh,ts_omit_taildrop,ts_omit_webclient,ts_omit_aws,ts_omit_kube,ts_omit_bird,ts_omit_capture,ts_omit_drive,ts_omit_tap,ts_omit_portmapper,ts_omit_wakeonlan,ts_omit_syspolicy,ts_omit_desktop_sessions`) and `-trimpath -ldflags="-s -w"`, keep `tailscale.enabled: false` by default at runtime (zero init cost for CLI/hooks or offline daemons), and also expose an optional `-tags notsnet` Nix package (`packages.<system>.agentelegraph-slim`) behind the `TailnetProvider` seam for minimal-footprint containers.
- **Drivers:** Preserves the zero-surprise single-binary promise (enabling `tailscale.enabled: true` in YAML works without swapping binaries), trims ~15–25% of `tsnet`'s ~23–37 MB uncompressed footprint via official `ts_omit_*` tags, adds zero startup latency to `< 10 ms` hooks (which never instantiate `tsnet.Server`), and still gives size-constrained Linux containers a `-tags notsnet` escape hatch.

### Alternatives Considered

- **Opt-in `-tags tsnet` only (default binary built without `tsnet`):** Smaller default binary (~12–18 MB vs. ~30–40 MB), but breaks single-binary ergonomics by forcing users to pick between two Nix packages whenever toggling `tailscale.enabled: true`.
- **Full unpruned `tsnet` with no `ts_omit_*` tags or `notsnet` seam:** Rejected because shipping unused Tailscale SSH, Taildrop, AWS, Kubernetes, and web-client subsystems inflates binary size and dependency attack surface with zero benefit.

## Local SQLite query store versus JetStream KV

- **Status:** Open (blocks `sqlite-storage-and-differential-verification-goal`).
- **Recommended default:** Keep pure-Go SQLite (`modernc.org/sqlite` `v1.64.0`) as the authoritative local inbox and query store (preserving migrations `0001`–`0017` verbatim so existing Rust `broker.sqlite3` files upgrade in place) while embedded NATS JetStream exclusively owns durable cross-node store-and-forward federation queues, relay custody, and optional event streaming.
- **Drivers:** `agentelegraph` relies on indexed multi-facet `POST /query` projections (`sessions`, `messages`, `threads`, `summary`), atomic `drain_unread` + `ack` lease transitions, and zero-downtime reading of existing `broker.sqlite3` databases; JetStream KV is a flat key/value bucket that cannot answer multi-column filtered SQL queries or read existing SQLite files.

### Alternatives Considered

- **Replace local SQLite completely with NATS JetStream KV and in-memory indexes:** Rejected because rebuilding relational filtering, `GROUP BY` summaries, `ack` lease scans, and `idempotency_key` uniqueness in memory re-invents a database, increases daemon RAM usage linearly with history, and breaks zero-friction upgrades from existing Rust `broker.sqlite3` databases.
- **Use `github.com/ncruces/go-sqlite3` (Wasm/`wazero`) or `github.com/mattn/go-sqlite3` (CGO):** `mattn/go-sqlite3` breaks `CGO_ENABLED=0` cross-compilation; `ncruces/go-sqlite3` is a strong pure-Go alternative (MIT), but `modernc.org/sqlite` (`v1.64.0`, BSD-3-Clause) avoids Wasm runtime instantiation overhead and ships direct native Go code with built-in `_txlock=immediate` DSN support.

## Federation wire cutover versus mixed HTTP bridge

- **Status:** Open (blocks `embedded-nats-jetstream-leaf-node-federation-engine`).
- **Recommended default:** Cut cross-node federation over cleanly to embedded NATS JetStream Leaf Nodes (default port `7422`, configurable via `federation.nats.leaf_port`, with optional explicit `federation.peers.<node>.leaf_url` or deterministic host derivation from `url` + `leaf_port`, replacing custom SQLite `federation_outbox` polling workers and HTTP `/federation/{ingest,pull,pull/ack}`), keep Plan 17 HTTP-outbox tuning keys inert during coexistence (removing them in `07/04`), expose a read-only local `GET /federation/status` telemetry endpoint, and parameterize `tests/nspawn/federation_chaos.py` by transport (`http` for Rust `federation-nspawn`, `nats` for Go `federation-nspawn-go`) across all six fault-injection scenarios.
- **Drivers:** Keeping custom HTTP federation workers alongside embedded NATS would duplicate the exact ~1,500 lines of retry/backoff/relay-pull/outbox plumbing Plan 18 exists to eliminate; upgrading a personal or small-team fleet of 2–5 machines together at cutover is straightforward.

### Alternatives Considered

- **Maintain a temporary HTTP `/federation/ingest` compatibility bridge alongside NATS Leaf Nodes:** Viable if mixed Rust-and-Go hosts must federate during a rolling fleet upgrade, but doubles the federation security perimeter and adds throwaway adapter code; only adopt if an operator requires rolling mixed-language upgrades.

## Event log default body redaction

- **Status:** Open (blocks `cloudevents-schema-catalog-and-redaction-invariants`).
- **Recommended default:** Ship `event_log.include_body: false` by default, emitting `body_bytes` and `body_sha256` metadata on `message.*` and `federation.*` events while allowing operators to opt into `event_log.include_body: true` when full transcript archival is desired, and structurally prohibiting secrets (`session_secret`, `admin_token`, peer tokens, NATS creds, Tailscale auth keys) regardless of setting.
- **Drivers:** Agent messages frequently carry proprietary source code, tokens pasted into prompts, or private discussion; defaulting to metadata-only makes the append-only event log safe to enable globally for operational timelines, delivery-latency analytics, and policy auditing while still letting opt-in users record full bodies.

### Alternatives Considered

- **Default `event_log.include_body: true`:** Convenient for full-text replay out of the box, but surprises privacy-conscious users by duplicating every agent prompt and response into rotated plaintext log files.

## Event log format: CloudEvents 1.0 NDJSON versus OpenTelemetry Logs

- **Decision:** Standardize on CloudEvents 1.0 JSON Lines (`NDJSON`) with UUIDv7 `id`, RFC 3339 nanosecond UTC `time`, versioned `type`, and pinned Draft 2020-12 `dataschema` URIs backed by `schemas/events/v1/*.schema.json`.
- **Drivers:** CloudEvents 1.0 is a CNCF standard designed explicitly for self-describing discrete domain state transitions with per-type `dataschema` versioning, zero vendor lock-in, and trivial idempotent bitemporal replay by any external consumer (analytical stores, bitemporal databases, log shippers, or CLI pipelines) without the broker knowing anything about downstream systems.

### Alternatives Considered

- **OpenTelemetry Logs Data Model (OTLP JSON/Protobuf):** Optimized for runtime telemetry (`Severity`, `TraceID`, `SpanID`, log bodies) rather than schema-versioned domain state-transition envelopes; downstream OTel collectors can trivially ingest CloudEvents NDJSON via standard `cloudevents.event_*` semantic conventions if desired.
- **Custom bespoke JSON envelope:** Rejected by Tier 1/4 reuse rules because CloudEvents 1.0 already solves standard envelope naming (`specversion`, `id`, `source`, `type`, `time`, `subject`, `dataschema`, `data`) across ecosystems.

## Wildcard glob matching: `gobwas/glob` over `doublestar` and `go-wildcard`

- **Decision:** Use `github.com/gobwas/glob` `v1.1.0` (MIT) compiled without a path separator (`glob.Compile(pattern)`) for session, workspace, thread, and policy `*`/`?` glob matching.
- **Drivers:** Live verification confirmed Rust `wildmatch 2` allows `*` to match across `/` (required for workspace globs such as `*/agentelegraph`), whereas `bmatcuk/doublestar/v4` stops `*` at `/` and `github.com/IGLOU-EU/go-wildcard` is deprecated and moved to GitLab; `gobwas/glob` without a separator matches `wildmatch 2` semantics cleanly and compiles patterns once.

### Alternatives Considered

- **`path.Match` (Go stdlib):** Rejected because `*` does not match `/` and bracket syntax errors differ from `wildmatch 2`.
- **`github.com/bmatcuk/doublestar/v4`:** Rejected because single `*` does not match across `/`, breaking existing workspace glob queries like `*/agentelegraph`.
