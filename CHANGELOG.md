# Changelog

All notable user-facing changes to `agentelegraph` are documented in this file.
Release headings follow Keep a Changelog conventions compatible with `cargo-dist` and `parse-changelog`.

## [0.7.0] - 2027-01-02

### Added

- **xAI Grok Build CLI lifecycle hooks and `/rename` title parity:** Added Grok lifecycle hook subcommands (`agentelegraph hook grok-session-start`, `grok-prompt-submit`, `grok-pre-tool-use`, and `grok-post-tool-use`), bundled `plugins/grok/hooks.json` (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`), resolved manual `/rename` session titles from `$GROK_HOME/sessions/<encoded-cwd>/<uuid>/summary.json` (with a bounded `.cwd` fallback scan), and updated `agentelegraph setup --clients grok` to non-destructively merge `"agentelegraph"` into `[plugins].enabled` in `~/.grok/config.toml` (#322).
- **Grok Nix plugin package, harness permissions, and E2E wiring:** Added `packages.<system>.grok-plugin`, `lib.harnessPermissions.grok.allow`, and Grok E2E wiring in `agentelegraph-live-test` and `agentelegraph-mux-e2e` alongside Phase 2 documentation across `docs/harnesses.md`, `docs/development.md`, and `README.md` (#321, #323, #324).

### Changed

- **Cohesive Go package splits:** Split oversized Go source files across `internal/broker/`, `internal/cli/`, `internal/hooks/`, `internal/natsfed/`, `internal/proxy/`, `internal/server/`, `internal/storage/`, and `internal/workarounds/` into cohesive intra-package domain files (#319).
- **Antigravity workaround retirement canaries:** Retired the superseded `stdio-background-hints` probe now that `plugins/antigravity/mcp_config.json` and `agentelegraph setup` default to stdio `agentelegraph mcp-proxy` (confirmed on `agy` 1.6.5), and narrowed `sidecar-agentapi-availability` so `agy` CLI shells exposing `agentapi` on `PATH` without documented CLI sidecar management report `host_surface: "agy-cli"` and `still-broken` rather than a false-positive `fixed` (#325).

## [0.6.1] - 2026-12-30

### Fixed

- **Early `POST /mcp` SSE header flush and keep-alives:** Committed `200 OK` and `text/event-stream` headers via `Flush()` as soon as the SDK dispatches non-`initialize` JSON-RPC calls over `POST /mcp` and started periodic `:\n\n` SSE keep-alives immediately (stopping the loop on write failure) so long-running `wait` and `send` calls do not stall or time out before returning while preserving `202 Accepted` for notifications and HTTP error statuses for invalid or `initialize` requests (#315).

## [0.6.0] - 2026-12-30

### Removed

- **SQLite migration tooling and `modernc.org/sqlite` dependency:** Removed `internal/storage/migrate/`, `cmd/agentelegraph/migrate_sqlite.go`, `migrations/`, `MigrationsFS`, `agentelegraph migrate-sqlite`, `storage.auto_migrate_sqlite`, `--db-path`, `storage.{db_path,busy_timeout_ms,synchronous}`, `plugins.storage.backends.sqlite`, and Nix module `dbPath` / `autoMigrateSqlite` / `"sqlite"` options so `bbolt` is the sole built-in storage backend (#313).
  Users who need to migrate pre-`bbolt` SQLite data can run the one-shot migrator from git tag `v0.5.0` (the final bridge release).
- **Deprecated configuration, CLI, and state-store compatibility shims:** Removed deprecated `storage.*` and `launch.sync_mux_title` YAML bridging (updating the OpenCode plugin and `muxe2e` to `AGENTELEGRAPH__PLUGINS__MULTIPLEXER__SYNC_TITLE`), legacy CLI `--from` caller fallback, legacy state-store filename/schema fallbacks, and the `/federation/ingest` 404 probe (#313).
- **Remaining Rust implementation traces and cutover scaffolding:** Removed Cargo `target/debug/` path checks, `.agents/skills.yaml` Rust family entry, `.gitignore` `/target/` entry, dual-binary conformance oracle hooks (`AGENTELEGRAPH_ORACLE_BIN`), and stale Rust/migration references across `README.md`, `skills/agentelegraph/SKILL.md`, `plans/README.md`, and `docs/` (#313).

## [0.5.0] - 2026-12-30

### Changed

- **Pure-Go single-binary rewrite (`CGO_ENABLED=0`):** Rewrote `agentelegraph` and its auxiliary harnesses (`agentelegraph-mux-e2e`, `agentelegraph-live-test`, `check-agy-workarounds`) as static `CGO_ENABLED=0` Go binaries built via `pkgs.buildGoModule` with `modelcontextprotocol/go-sdk` compact six-tool Streamable HTTP MCP, store-backed `Mcp-Session-Id` restoration, `net/http` REST and security middleware, `spf13/cobra` CLI, `< 10 ms` lazy harness hooks, `mcp-proxy` reconnect proxying, `creack/pty` `launch`, and `push-bridge` (#280, #284, #287, #296, #298, #299, #302, #303, #308, #309).
- **Embedded NATS JetStream Leaf Node federation:** Replaced custom SQLite `federation_outbox` polling workers and HTTP `/federation/{ingest,pull,ack}` sweeps with in-process `nats-server/v2` JetStream (`FED_OUT`, `FED_RELAY`) and Leaf Nodes (`federation.nats.leaf_port`, `federation.peers.<node>.leaf_url`), preserving `session@node` store-and-forward delivery, relay custody across disjoint sleep windows, remote revoke tombstones, reverse `delivery_receipt` and `ack` sync, per-peer subject-prefix ACLs, and `GET /federation/status` telemetry (#297, #303, #305).

### Added

- **Embedded `bbolt` active store and one-time SQLite migration:** Added `internal/storage/bbolt` (`storage.bbolt_path`, default `~/.local/share/agentelegraph/broker.bbolt`, `0o600` inside `0o700` directory) as the atomic single-file active broker store verified via `pgregory.net/rapid` stateful differential, `SIGKILL` crash, and `bbolt.Compact` tests, alongside `agentelegraph migrate-sqlite` and opt-in first-boot `storage.auto_migrate_sqlite` for one-shot read-only upgrades from legacy `broker.sqlite3` (`0001`–`0017`) databases (#291, #292, #295, #305, #307).
- **Tiered monthly `zstd` archiving and transparent historical queries:** Added declarative `storage.archive` retention policies (`min_age`, `max_age`, `max_active_bytes`, `max_active_messages`, `target_ratio`, `mode`, `rules`) with crash-safe two-phase sealing into monthly `zstd`-compressed NDJSON partitions (`YYYY-MM.ndjson.zst`) and `YYYY-MM.meta.json` manifests, transparent manifest-pruned merged reads across `POST /query`, `GET /messages/{id}`, `register`, and CLI flags (`--include-archive` / `--no-archive`) via `include_archive`, immutable archived record enforcement, and `agentelegraph archive {status,run,export,purge}` commands (#290, #293, #294, #304, #305).
- **Opt-in embedded `tailscale.com/tsnet` networking and slim binary:** Added opt-in userspace `tsnet` transport (`tailscale.enabled`, default `false`) for tailnet HTTP/MCP and `LocalClient.WhoIs` + Tailscale Grants-authenticated NATS Leaf Nodes bridged over an ephemeral `127.0.0.1:0` loopback splice, pruned with `ts_omit_*` build tags in `packages.<system>.agentelegraph` and accompanied by a `-tags notsnet` `packages.<system>.agentelegraph-slim` package (#300, #301, #309).
- **Downstream-agnostic CloudEvents 1.0 NDJSON event log:** Added `event_log` emission for authoritative broker transitions (`session.*`, `message.*`, `ack.*`, `alert.*`, `awareness.*`, `policy.denied`, `federation.*`) with UUIDv7 `id`, RFC 3339 nanosecond UTC `time`, pinned Draft 2020-12 payload schemas (`schemas/events/v1/*.schema.json`), default metadata-only body redaction (`event_log.include_body: false`), structural secret exclusion, and rotating `0o600` file, `stdout`, and optional local JetStream (`AG_EVENTS`) sinks (#283, #286, #302).

### Removed

- **Retired Rust toolchain and runtime SQLite store:** Removed `Cargo.toml`, `Cargo.lock`, `src/`, `crates/`, `dist-workspace.toml`, `nix/rust.nix`, Rust flake checks, and the Go runtime SQLite store (`internal/storage/sqlite/`), confining `modernc.org/sqlite` strictly to the one-time `migrate-sqlite` upgrade bridge (#307, #309).

## [0.4.0] - 2026-12-29

### Added

- **Node identity and federation configuration schema:** Added `node.id` and `federation.*` configuration (`mode`, `peers`, `default_relay`, timeouts, and retry settings) with `url::Url` validation, startup secret resolution via shared `SecretSource`, rejection of inline peer secrets and URL userinfo credentials, and automatic scrubbing of peer `secret_env` variables from spawned `wake_command` children (#266, #269).
- **Host-scoped `session@node` routing and destination policy:** Added typed `NodeId`, `PeerAddress`, and UUIDv7 `EnvelopeId` parsing with `session@node` routing via direct peers or fallback relays, local-only `to_filter` broadcast guards, and destination-side `policy.grants` evaluation against canonical `from_session@from_node` senders without leaking local `role:<name>` bindings (#267, #271).
- **SQLite migration `0017` federation outbox and store parity:** Added SQLite migration `0017` introducing `federation_outbox` and `DeliveryState::QueuedForPeer` while dropping the `messages.to_session` foreign key safely, paired with atomic federation storage APIs and full `store_differential` parity between `BrokerState` and `SqliteStore` (#268, #270).
- **Authenticated federation ingest, pull, and anti-spoofing perimeter:** Added per-peer constant-time bearer authentication on `X-Agentelegraph-Node-Id` for `POST /federation/ingest` (plus `/federation/pull` and `/federation/ack` in relay mode) with origin anti-spoofing guards, fail-closed `policy.grants` enforcement before storage, deduplicated local wakeup via `notify_local_arrival`, and peer-isolated relay custody (#268, #272).
- **Supervised outbox forwarder and relay custody mode:** Added a `JoinSet`- and `CancellationToken`-supervised `FederationForwarder` with `.no_proxy()` HTTP delivery, bounded response reads, exponential retry backoff, dead-lettering of permanent `4xx` rejections, automatic fallback to configured relays, and startup/periodic `federation.mode: relay` wake-draining (#266, #274).
- **Partition-aware `queued_for_peer` queries, awareness, and alerts:** Extended `BrokerState`, SQLite queries, thread summaries (`queued_for_peer_count`), CLI `--state` filtering, `caller_awareness` footers, cards, and unread-timeout alerts to surface peer-buffered outbound messages accurately without false local `stale` warnings or premature `ack_deadline_at_ms` leases (#275).
- **Remote revoke tombstones and reverse delivery/ack sync:** Added guaranteed local cancellation for still-queued sends, best-effort remote `revoke` tombstones (`remote_revoke_queued`) once handed off to a peer or relay, and fail-closed reverse `delivery_receipt` and monotonic `ack` synchronization across hops and replays (#276).
- **NixOS service module and opt-in `systemd-nspawn` chaos suite:** Added a hardened `nix/modules/nixos.nix` systemd service module with typed `node`, `federation`, and `server` security options in `nix/modules/common-options.nix`, `nix/nspawn/federation-nodes.nix` topologies, an opt-in Linux `legacyPackages.<linux-system>.tests.federation-nspawn` chaos test suite exercising network partitions, relay sleep, `SIGKILL`, `nft` + `tc netem` dedup, and anti-spoofing, and updated `docs/networking.md` (#273, #277).

### Changed

- **Shared `SecretSource`, HTTP task supervision, and FK-independent pruning:** Unified environment and file secret validation behind `SecretSource`, reserved `"federation"` from `server.mcp_path`, generalized HTTP background task supervision to cancel and join workers in reverse startup order, and switched expired-session pruning to explicit same-transaction message deletion independent of `ON DELETE CASCADE` (#266, #268).

## [0.3.0] - 2026-12-28

### Added

- **xAI Grok Build CLI adapter and plugin bundle:** Added Day-1 `grok` CLI support across `HarnessAdapter`, `agentelegraph setup --clients grok`, `agentelegraph launch grok`, ambient credential lookup, `wake_command` isolation, and opt-in live/multiplexer test runners, alongside a portable `agent-plugins.org` v1.1.0 plugin bundle (`plugins/grok/plugin.json` and `plugins/grok/mcp.json`) backed by an explicit `McpConfigSchema` enum (#256).
- **Agents Window desktop setup target:** Added `agentelegraph setup --clients agents-window` (and alias `--clients grok-desktop`) to non-destructively merge `mcpServers.agentelegraph_broker` into `~/.cursor/mcp.json` in default `agentelegraph mcp-proxy` stdio mode or `--direct-http` Streamable HTTP mode while auto-detecting `~/.cursor/` and refusing `/nix/store` symlinks (#253).
- **Closed-loop unread resolution tracking:** Added SQLite migration `0016_unread_surfaced_tracking.sql` (`unread_surfaced_at_ms`, `unread_resolved_notified_at_ms`, and partial index `idx_messages_pending_unread_resolutions`) to record pending outbound messages surfaced in `⏳ Unread outbound` footers or fired `⏳ ❯` unread-timeout alerts, atomically claim one-time `caller_awareness.resolved_outbound` closures (`✅ Read` with wait duration or `↩️ Revoked`) on the sender's next rendered broker command (including across broker restarts and in zero-echo `push-bridge` payloads), and keep read-only queries, timed-out waits, cancelled sends, hook registrations, and `mcp-proxy` reconnect rebinding non-consuming (#262).

### Changed

- **Bounded in-broker send handoff and immediate JSON awareness:** Added a `<= 50 ms` `WakeupHub` delivery handoff for single-recipient and `to_filter` sends so immediately drained messages return `state: "delivered"` with zero `pending_outbound`, kept structured `caller_awareness.pending_outbound` JSON immediate regardless of age, and raised the shipped `display.outbound_unread_min_age_seconds` default (`0 → 30`) so human terminal footers suppress `0s ago` noise (#260).
- **Restructured README and vendor-grouped capabilities matrix:** Reorganized `README.md` and `docs/harnesses.md` around a unified vendor-grouped CLI, Desktop, and Cloud capabilities matrix (covering Antigravity, Claude, Codex, OpenCode, and xAI Grok/Agents Window/Grok Bot) with explicit idle-wakeup, Tailscale, and remote-HTTPS boundary guidance across `docs/networking.md` (#257).
- **Data-driven setup, harness launch, credential, and lifecycle hook seams:** Refactored `agentelegraph setup` around a declarative desktop JSON client registry and `BTreeMap` config snapshot, generalized launch and credential dispatch onto `HarnessAdapter`, and extracted shared hook runtime, pre-registration, `PreToolUse` patching, and `PostToolUse` credential caching helpers into `src/hooks/lifecycle.rs` (#251, #252, #254).

### Fixed

- **Antigravity `hooks.json` top-level hook group naming:** Renamed the top-level group in `plugins/antigravity/hooks.json` from `"hooks"` to `"agentelegraph"` so `agy plugin validate --strict` passes without warnings while preserving all lifecycle events, matchers, commands, and timeouts (#258).

## [0.2.3] - 2026-12-28

### Changed

- **Reserved broker system session ID renamed to `_broker`:** Renamed `BROKER_SYSTEM_SESSION_ID` from `"agentelegraph"` to `"_broker"` across the Rust broker, OpenCode plugin, static `sessions.identities` validation, workspace default naming, tests, and documentation so sessions inside the `agentelegraph` repository can register as `"agentelegraph"` (#248).

## [0.2.2] - 2026-12-27

### Added

- **Typed Nix service module options and storage backend dispatch:** Added typed Nix module options for `plugins`, `sessions.identities` (including `wake_*`), `messages`, `policy`, and `display`, wired `serve` to dispatch `plugins.storage.backend`, and aligned sparse `config/schema.yaml`, `setup`, and `flake.nix` exports (#237).
- **Pure in-memory query engine and differential oracle:** Added pure `BrokerState::query` execution paired with a full differential query oracle against SQLite and retired legacy store query shims (#241).
- **Unified integration harness and live-broker E2E coverage:** Added a unified integration test harness and expanded live-broker CLI and unread-alert end-to-end test coverage (#244).

### Changed

- **Unified SQLite message decoding and query hardening:** Consolidated SQLite message projection and decoding, switched `Threads` aggregation to a single pass, moved reads to `DEFERRED` transactions, used `i128` age arithmetic, added a schema downgrade guard, and hardened `prune_expired` (#236).
- **Unified CLI response shell and protocol parity:** Consolidated CLI rendering behind a unified response shell with `CommandEnvelope<T>` client parity, aligned MCP and HTTP `query` semantics, defaulted `unread` to `--no-body`, and filtered SSE frames consistently (#242).
- **Documentation, schema, and canary ANSI parity:** Aligned configuration documentation, JSON Schema exports, and Antigravity workaround canary ANSI handling (#243).

### Fixed

- **Multiplexer targeting, launch hygiene, and bounded transcript reads:** Fixed async `tmux -t <TMUX_PANE> --` targeting, nested `CODEX_THREAD_ID` scrubbing, bounded transcript tail reads, and `util::shell` environment variable validation (#238).
- **Display escaping, color handling, and table rendering:** Fixed ANSI stripping, `NO_COLOR` and compound SGR handling, Markdown escaping, awareness footer bounds, and shared `comfy-table` rendering (#239).

### Removed

- **Removed `cmux` multiplexer support:** Removed `cmux` support across runtime title sync, surface caching, configuration (`launch.sync_cmux_workspace` and `plugins.multiplexer.order`), documentation, and tests while retaining `tmux` and OSC 2 terminal title sync (#246).

## [0.2.1] - 2026-12-26

### Added

- **Per-identity wake commands:** Added optional per-identity `wake_command` configuration across Antigravity, Claude Code, Codex, and OpenCode so idle headless bots can be woken automatically on inbound messages (#220).
- **Started-lapse sender alerts and full ack-lease renewal:** Added `ack_timeout_alert` notifications to senders when an acknowledged `started` lease lapses, alongside non-terminal ack-lease renewal and heartbeat support across the ack lifecycle (#219).
- **HTTP security middleware and authenticated waiter cancellation:** Added `Host`, `Origin`, and request body-size enforcement middleware, `server.allowed_hosts` for Tailscale and non-loopback `/mcp` binds, and authenticated `POST /waiters/cancel` (#226).
- **Durable push-bridge outbox and graceful shutdown:** Added a durable retry outbox, `SIGTERM` shutdown handling, and shared alert-card rendering to `agentelegraph push-bridge` (#225).

### Changed

- **Atomic ack promotion and pre-start redelivery:** Made `ack` atomically promote `Pending` messages to `Delivered` and restricted ack-timeout redelivery to pre-start leases so in-flight work is never duplicated (#219).
- **Unified locked credential store and six-tool hook patcher:** Consolidated credential storage behind a `std::fs::File::lock`-locked `0o600` store and shared six-tool `PreToolUse` hook patching across harnesses, resolving Codex pre-registration lockout and `on-demand`/`send-only` MCP tool handling (#222, #227).
- **Atomic batch sends, alert sweeps, and WAL permissions:** Wrapped multi-recipient batch sends and alert sweeps in single SQLite transactions and tightened SQLite WAL sidecar files to `0o600` permissions (#224).

### Fixed

- **OpenCode zero-echo delivery and persistence:** Fixed OpenCode plugin zero-echo delivery, disk state persistence, and broker parity (#223).
- **CLI send dry-run and wait-reply handling:** Fixed `agentelegraph send --dry-run` card rendering, `--wait-reply` fallback behavior, and filter guards (#228).
- **Antigravity PTY shutdown and cancel flush:** Fixed the Antigravity PTY `SIGTERM` `--continue` deadlock, flushed cancel HTTP requests on exit, and guarded prompt origin handling (#229).
- **Session ownership epochs and activity refresh:** Enforced session ownership epochs to prevent stale-session takeover while refreshing live activity and auth checks (#230).
- **MCP proxy reconnect hardening:** Hardened `agentelegraph mcp-proxy` reconnect flows, startup configuration handling, and credential injection (#231).
- **Alert spoofing defense, query redaction, and pagination:** Blocked alert spoofing, enforced `include_body: false` redaction in queries, and switched `since_id` pagination to primary-key seek queries (#232).
- **MCP stream cleanup, DELETE ownership, and push channel safety:** Cleaned up dropped `/mcp` streams promptly, enforced owner checks on `DELETE /mcp`, and hardened push channel safety (#233).

## [0.2.0] - 2026-12-21

### Added

- **Permanent bot identities:** Added `sessions.identities.<id>` with `secret_env` or `secret_file` authentication, optional `description`, and `allow_takeover` (default `true`) so named bots retain their identity, secret, and message history across vendor switches and authorized takeovers (#178).
- **Sender idempotency keys:** Added optional sender-scoped `idempotency_key` support on `send` so retries return the original message with `deduplicated: true` without duplicate wakeups, conflicting payloads return HTTP `409 Conflict`, and `agentelegraph mcp-proxy` retries keyed single-recipient sends across reconnects (#180).
- **Messaging ACLs and broadcast policy:** Added default-deny, additive-only `policy.grants` (`from`, `to`, and `broadcast`) paired with `policy.enforce` and permanent-identity `roles` (`role:<name>` or session globs) to restrict direct sends and `to_filter` broadcasts atomically with HTTP `403 Forbidden` (#182).
- **Conversation history retrieval:** Added read-only caller-scoped message history via `query`, `agentelegraph messages`, and `register` (`include_recent_messages`, capped at 50 rows) so bots recover delivered context across harness switches (#183, #198, #201, #203).
- **Explicit acknowledgments and crash-visible ack leases:** Added orthogonal `AckState` progress tracking via MCP `ack`, HTTP `POST /messages/{id}/status`, `agentelegraph ack`, and `agentelegraph status --message`, plus opt-in `require_ack` and `ack_timeout_seconds` leases that surface `ack_expired` and optional bounded re-queue when recipients crash mid-turn (#186, #189, #202).
- **Activity and wait-time view:** Added metadata-only `agentelegraph activity` backed by `POST /query` to inspect live peer listener states and pending wait durations in aligned tables without exposing message bodies (#191, #203).
- **Uniform read-only query model and outbound awareness:** Added a unified relational query surface (`POST /query`, MCP `query`, and `agentelegraph query`, `unread`, `messages`, and `activity`) backed by single-engine indexed SQLite `sea-query` execution, plus `CommandEnvelope<T>` responses with bounded `caller_awareness` footers for unread inbound and outbound messages (#192, #194, #198, #199, #201, #202, #203).
- **Unread timeout alerts:** Added configurable `messages.default_unread_alert_after_seconds` (default `300`), `messages.unread_alert_poll_interval_ms` (`1000`), `display.unread_alert_prefix`, per-send `notify_if_unread_after_seconds` (`0` disables), durable alert deadlines with an out-of-order `BTreeSet` migration runner, a supervised background sweeper with anti-loop and `send-only`/inactive/delivered/revoked suppression, and compact unread-timeout alert cards (#204, #209, #211, #212).
- **Peer conversation IDs and session metadata:** Added optional `conversation_id` and bounded `metadata` across storage, `register`, `query`, `send`, HTTP, and CLI (`--conversation-id`, `--filter-conversation-id`, `--verbose`, `--json`), automatic secret-safe injection across Antigravity, Claude Code, OpenCode, Codex, and `agentelegraph launch`, plus coordinator transcript lookup (`transcript.jsonl` / `conversation://<id>`), status-line join keys, and loopback privacy guardrails (#206, #210, #213, #214).
- **Layered system configuration and Nix plugin foundation:** Added optional system configuration layering via `--system-config`, `AGENTELEGRAPH_SYSTEM_CONFIG`, or `/etc/agentelegraph/config.yaml` backed by native `cli-plugin-config` system layering and snake-case `AGENTELEGRAPH__*` environment overrides, plugin alias validation for `plugins.storage.backend` and `plugins.multiplexer.order`, a legacy `storage.*` / `launch.sync_*` deprecation bridge, and shared `services.agentelegraph.plugins` Nix module options in `nix/modules/` (#169, #176, #195).
- **Multi-bot and networking operator guides:** Added `docs/multi-bot-workflows.md` and `docs/networking.md` covering permanent identities, grants, acknowledgments, and Tailscale Serve / WireGuard multi-machine binds alongside updated `server.host` documentation (#193).

### Changed

- **Compact six-tool MCP catalog and uniform transport cutover:** Consolidated the advertised MCP surface to six flat Draft 2020-12 tools (`register`, `query`, `send`, `revoke`, `wait`, `ack`, `<= 4,500 B`), retired legacy MCP tool aliases and split HTTP read routes in favor of `POST /query`, replaced legacy `sessions` / `list` CLI subcommands with `query` and `unread`, and cut over all harness plugins, hooks, permissions, and docs (#202, #203, #205).
- **Crate-backed utilities and display rendering:** Adopted `humantime` for compound duration parsing and formatting (`1m30s`, `500ms`), `shlex` and `wildmatch` for shell quoting and glob matching, `textwrap` and `comfy-table` for Unicode-width card wrapping and deterministic tables, and `sse-stream` for unified proxy and client SSE parsing (#168, #175, #177, #188).
- **Internal architecture and pre-0.2.0 modularization:** Unified harness dispatch behind `HarnessAdapter`, split oversized CLI, client, hook, and MCP modules into cohesive submodules with separate test files, and switched HTTP handlers to compact `ApiError` responses (#184, #216).

### Fixed

- **Atomic secret and state file writes:** Hardened Claude session secret files, Antigravity hook state caches, and registration timing writes with `tempfile`-backed atomic same-filesystem renames, `0o600` file permissions, `sync_all`, and owner-only `0o700` directories (#166).
- **ANSI parsing and XDG path resolution:** Replaced the custom ANSI escape parser with `anstyle-parse` for full VT100 and chunk-split UTF-8 handling in launch stream matchers, and standardized XDG cache and state directory lookup via `etcetera` across macOS and Linux (#167).
- **Antigravity workaround canary reliability:** Auto-confirmed the interactive `agy` project-trust prompt in tmux-backed `check-agy-workarounds` canaries and tightened post-push wake filtering so `mcp-push-channel-capability` no longer times out as inconclusive (#171).
- **Unread alert rendering, async stdin, and proxy backpressure:** Unified `agentelegraph messages` unread-timeout alert rendering with `wait` via the shared alert card, switched async `send` stdin reads to non-blocking `tokio::io`, and bounded `agentelegraph mcp-proxy` stdout writes with `mpsc::channel(256)` (#216).

## [0.1.1] - 2026-12-18

### Added

- Added `claude-desktop` setup support to `agentelegraph setup`, non-destructively merging `mcpServers.agentelegraph_broker` via `agentelegraph mcp-proxy` into `claude_desktop_config.json` and auto-detecting Claude Desktop only when its config directory already exists (#163).
- Documented the CLI coding harness versus desktop app capability matrix across `Antigravity.app`, `OpenCode Desktop`, `Claude Desktop`, `Codex Desktop`, and `ChatGPT.app` in `docs/harnesses.md` and `README.md` (#163).
- Added hero banner assets (`docs/assets/banner.png` and `docs/assets/banner.jpg`) for `README.md` and repository previews (#162).

### Changed

- Rewrote `README.md` around real rendered conversation examples, an architecture overview, explicit limitations, and Homebrew-first installation instructions, and split reference guides into `docs/harnesses.md`, `docs/cli-and-mcp.md`, and `docs/development.md` (#161).

## [0.1.0] - 2026-12-18

Initial public release of `agentelegraph`, a local Streamable HTTP MCP broker in Rust and SQLite for peer-to-peer messaging across interactive AI coding agent sessions.

### Added

- **Core MCP broker and durable storage:** Built a loopback Streamable HTTP MCP server (`127.0.0.1:7337/mcp`) backed by WAL-mode SQLite with configurable `storage.synchronous` durability (`full` by default), per-session secret binding, persisted MCP session restoration across restarts, serialized parallel binding, and core MCP tools (`register`, `list_sessions`, `send_message`, `wait_for_message`, `revoke_message`) (#1, #4, #37, #92, #141, #159).
- **Delivery modes and targeting:** Added `listen`, `on-demand`, and `send-only` registration modes, single-call synchronous request/reply (`wait_reply_seconds`), recipient liveness feedback, and faceted glob fan-out (`to_filter` with `min_recipients` and `max_recipients` guards) (#11, #37, #42, #138).
- **Cross-vendor plugins and push delivery:** Shipped first-party harness plugins for Antigravity CLI (background `wait_for_message`, `SessionStart` hooks, resume/secret caching, and surface-aware `--continue`/`--resume`), Claude Code (native MCP Channels push), Codex, and OpenCode (TypeScript plugin with TUI toasts), plus `agentelegraph push-bridge` for `Antigravity.app` autonomous wakeups and cross-harness hook pre-registration (#6, #36, #77, #80, #99, #142, #143, #144, #145, #149, #152, #153).
- **Zero-downtime reconnect proxy:** Added `agentelegraph mcp-proxy` over stdio to transparently reconnect across broker restarts, re-bind cached credentials, and resume parked listeners without waking idle agents (#146, #149).
- **CLI, launching, and synchronized naming:** Added `agentelegraph launch` with pre-launch session-name collision prompts, `--no-agentelegraph` bypass, and synchronized broker, conversation, and terminal/multiplexer (`cmux`, `tmux`, OSC 2) titles, alongside direct HTTP-backed CLI commands (`send`, `wait`, `revoke`, `sessions`, `status`, `cancel-waiter`) and `agentelegraph setup` (#6, #10, #14, #23, #28, #72, #75, #129, #140, #147).
- **Programmatic display and layered configuration:** Added zero-echo Markdown blockquote message cards, `agentelegraph preview`, and layered YAML configuration with JSON Schema export and `agentelegraph config` subcommands (#19, #27, #30, #44, #69, #118, #122, #148).
- **Packaging and test harnesses:** Added Nix flake packages, Home Manager and nix-darwin service modules, local `cargo-dist` GitHub Releases and Homebrew tap packaging (`nhooey/tap/agentelegraph`), a live four-agent ring test (`agentelegraph-live-test`), a declarative Rust `tmux` soak driver (`agentelegraph-mux-e2e`), and upstream Antigravity workaround canaries (`check-agy-workarounds`) (#3, #52, #76, #94, #158, #160).

[0.7.0]: https://github.com/nhooey/agentelegraph/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/nhooey/agentelegraph/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/nhooey/agentelegraph/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/nhooey/agentelegraph/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/nhooey/agentelegraph/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/nhooey/agentelegraph/compare/v0.2.3...v0.3.0
[0.2.3]: https://github.com/nhooey/agentelegraph/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/nhooey/agentelegraph/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/nhooey/agentelegraph/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/nhooey/agentelegraph/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/nhooey/agentelegraph/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/nhooey/agentelegraph/releases/tag/v0.1.0
