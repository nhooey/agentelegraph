# Decisions — Multi-machine store-and-forward federation

## Reuse and dependency verification

| Sub-capability | Tier | Pinned library / tool | Verified public API entry point |
| --- | --- | --- | --- |
| Transactional local outbox, idempotent ingest index, and WAL durability | 2 / 4 (Local store over `rusqlite 0.38.0`, `sea-query 1.0.2`, `sea-query-rusqlite 0.8`) | `src/storage/sqlite/` + `rusqlite`, `sea-query`, `sea-query-rusqlite` | `Connection::transaction_with_behavior(TransactionBehavior::Immediate)`, `sea_query::Query::{select, insert, update}`, `MIGRATIONS` + `preserve_sqlite_sequence` |
| Peer HTTP client, authenticated ingest routes, and supervised retry workers | 2 / 4 (Local server/client over `reqwest 0.12.28`, `axum 0.8.9`, `tokio 1.54.1`, `tokio-util 0.7.20`) | `src/server/http.rs`, `src/client/mod.rs` + `reqwest`, `axum`, `tokio`, `tokio-util` | `reqwest::ClientBuilder::{connect_timeout, no_proxy}`, `axum::routing::post`, `axum::middleware::from_fn_with_state`, `tokio::task::JoinSet`, `tokio::sync::Notify`, `tokio_util::sync::CancellationToken` |
| Strict peer endpoint URL parsing and validation (`federation.peers.<node>.url`) | 4 (Already pinned transitively in `Cargo.lock` as `url 2.5.9`; declare direct dependency) | `url 2.5.9` | `url::Url::parse`, `Url::scheme`, `Url::host_str`, `Url::cannot_be_a_base` |
| Time-ordered globally unique envelope IDs (`EnvelopeId`) | 4 (Already in `Cargo.toml` and `Cargo.lock` as `uuid 1.29.3`; enable `"v7"` feature) | `uuid 1.29.3` (`features = ["v4", "v7"]`) | `uuid::Uuid::now_v7`, `uuid::Uuid::new_v7`, `uuid::Timestamp::from_unix` |
| Shared env/file secret loading and constant-time comparison | 3 (Factor out shared `SecretSource` from `src/broker/identities.rs` and `src/server/http.rs`) | `src/core/model/ids.rs` + `cli-plugin-config` | `SessionSecret::parse`, `SessionSecret::constant_time_eq`, `cli_plugin_config::expand_tilde` |
| Destination-side cross-node additive messaging grants | 2 (Existing local unit over `wildmatch 2`) | `src/core/policy.rs` + `src/core/filter.rs` | `PolicyConfig::is_enforced`, `evaluate_direct_send`, `glob_match` |
| Dual-backend (`SqliteStore` vs. `InMemoryStore`) differential verification | 2 / 4 (Existing local harness over `proptest 1.12.0`) | `src/storage/contract_tests.rs` + `tests/integration/store_differential/` | `proptest::proptest!`, `run_differential_sequence` |
| Declarative Linux multi-node containers and kernel fault injection | 1 (Native NixOS test framework, `systemd-nspawn`, and Linux netstack built-ins) | `nixpkgs` (`pkgs.testers.runNixOSTest` with `containers.<name>`), `iproute2`, `nftables` | `pkgs.testers.runNixOSTest { containers = { ... }; testScript = builtins.readFile ...; }`, `ip link set`, `nft add rule bridge`, `tc qdisc add ... netem` |

### Explicit compromise disclosures

- **Direct `url 2.5.9` dependency and `uuid` `"v7"` feature:** Both crates are already pinned in `Cargo.lock`; promoting `url` to a direct dependency avoids hand-rolling URL validation regexes, and enabling `uuid`'s `"v7"` feature gives RFC 9562 time-ordered IDs with zero new crate downloads.
- **Trusted-relay custody without per-origin cryptographic signatures in MVP:** A peer explicitly configured with `trusted_relay: true` and an allow-listed `relay_for_nodes` set is trusted to preserve `origin_node` when forwarding buffered envelopes across disjoint laptop sleep windows.
  This compromise is bounded behind the `FederationEnvelope` wire contract so Phase 2 can add optional Ed25519 origin signatures without changing routing or SQLite outbox tables.
- **Standalone Python test script loaded via `builtins.readFile`:** `pkgs.testers.runNixOSTest` drives `containers.<name>` using NixOS's built-in Python test driver (`testScript`); keeping the script in a standalone tracked file (`tests/nspawn/federation_chaos.py`, formatted/linted with proper `.py` extension) avoids inline script strings in `.nix` files while reusing NixOS's Tier 1 container lifecycle, private netns, and automatic teardown without writing a custom host-root Rust harness.

## Store-and-forward SQLite outbox versus NATS JetStream Leaf Nodes and Raft

- **Decision:** Implement federation directly inside `agentelegraph` using a transactional SQLite `federation_outbox` table, authenticated HTTP `POST /federation/ingest` (plus `POST /federation/pull` against a configured relay), and an optional always-on `agentelegraph` daemon running in `federation.mode: relay`.
- **Drivers:** Preserves `agentelegraph`'s single-binary SQLite-only deployment model on macOS and Linux, guarantees every host stays 100% available for local agent traffic during offline or sleep windows, and keeps `send`, `revoke`, `query`, `caller_awareness`, `WakeupHub`, `PushChannelRegistry`, and `wake_command` inside one atomic database transaction per host.

### Alternatives Considered

- **NATS JetStream Leaf Nodes (`nats-server` + JetStream Domains + stream sourcing):** NATS JetStream natively supports offline store-and-forward leaf nodes with outbound-only hub connections and `$JS.<DOMAIN>.API` stream sourcing.
  Rejected for MVP because deploying and operating a second always-on `nats-server` daemon with NKey/JWT credentials on every laptop and relay doubles operational surface, splits durable state outside SQLite (breaking atomic local `revoke`, `query`, and `caller_awareness` consistency), and still requires custom bridge workers to drive `WakeupHub`, `wake_command`, and destination `policy.grants`.
- **Embedded Raft or multi-master SQLite replication (OpenRaft, LiteFS, rqlite):** Rejected because two-laptop topologies cannot maintain consensus quorum whenever one laptop sleeps, causing local writes to stall during the exact offline windows federation exists to survive.
- **CRDT log replication across peers:** Rejected because `agentelegraph` relies on single-consumer destructive transitions (`drain_unread`, `revoke` racing delivery, `ack_state` leases, and fail-closed `policy.grants`) that require a single authoritative writer per recipient inbox rather than multi-writer eventual merge.

## Single-writer local inbox authority and host-scoped addressing

- **Decision:** Keep each daemon strictly authoritative for its own local `sessions` and inbound `messages`, disable federation by default (`node.id: null`, `federation.mode: disabled`), route bare `session` locally, and route qualified `session@node` via `federation.peers` (normalizing `session@<local-node>` to local).
- **Drivers:** Eliminates split-brain inbox mutations and remote-session phantom rows in `sessions`; when `laptop-2` stores an ingested message with `from_session: "hank@laptop-1"` and `to_session: "agnes"`, replying directly to `from_session` routes back to `laptop-1` automatically with zero extra harness or MCP schema complexity.

### Alternatives Considered

- **Global flat session namespace with implicit cross-node discovery:** Rejected because session collisions (`main`, `worker-1`) across laptops become ambiguous during partitions and require distributed name consensus or presence gossip before a single message can be sent.
- **Insert synthetic shadow rows for remote recipients into local `sessions`:** Rejected because shadow rows pollute `list_sessions`, `QueryView::Sessions`, `to_filter` broadcasts, and `prune_expired`; relaxing the `messages.to_session` foreign key in migration `0017` while validating local targets explicitly inside storage transactions keeps `sessions` strictly local.

## Destination-side policy evaluation and anti-spoofing perimeter

- **Decision:** Authenticate every inbound `/federation/*` request per peer (`X-Agentelegraph-Node-Id` plus constant-time `Authorization: Bearer <secret>` resolved strictly from env/file sources), reject forged `origin_node`, `_broker`, and `agentelegraph.*` metadata fail-closed, and run the destination node's `policy.grants` authoritatively on canonical `from_session@from_node` → `to_session`.
- **Drivers:** Aligns with `agentelegraph`'s Tailscale/WireGuard network perimeter and default-deny additive grants model: even if a remote host misconfigures or disables its own `policy.enforce`, the receiving host enforces its own grants locally and never leaks unauthorized local session names on denial.

### Alternatives Considered

- **Single shared cluster-wide federation token:** Rejected because any compromised peer could impersonate any other `origin_node` to bypass destination `policy.grants` and poison deduplication namespaces.
- **Trust sender-side `policy.grants` and skip destination evaluation:** Rejected because federation spans separate administrative hosts where the receiver owns authorization for its local agents and `wake_command` execution.

## Partition-aware delivery states, revokes, and acknowledgment leases

- **Decision:** Add `DeliveryState::QueuedForPeer` (`"queued_for_peer"`) for outbound federated messages awaiting confirmed ingestion at the destination node, transition the origin's local record to `pending` upon destination ingest and `delivered` upon reverse `delivery_receipt` (starting `ack_deadline_at_ms` only after remote delivery), guarantee atomic local `revoke` while `queued_for_peer`, enqueue best-effort remote `revoke` tombstones once handed off, and propagate recipient `ack` transitions back via reverse outbox rows.
- **Drivers:** Gives agents and humans honest visibility during partitions without false `delivered` claims or overnight `ack_timeout` expiries while a destination laptop sleeps, and keeps `caller_awareness` and `unread_alert` accurate once the remote recipient drains or acknowledges the message.

### Alternatives Considered

- **Mark outbound federated messages `delivered` as soon as the local outbox accepts them:** Rejected because senders would lose unread awareness, `revoke` visibility, and partition alerts while messages sit unsent on a disconnected laptop.
- **Forbid `revoke` on federated messages after local enqueue:** Rejected because revoking a message that is still sitting locally in `queued_for_peer` is 100% atomic and prevents accidental sends from leaving a sleeping laptop, while best-effort remote tombstones handle post-handoff revokes honestly when the recipient has not yet drained.

## Sandboxed `runNixOSTest` containers versus standalone host `systemd-nspawn` runner

- **Decision:** Run the six-scenario multi-node chaos suite using NixOS's native Tier 1 `pkgs.testers.runNixOSTest` with `containers.<name>` (`relay`, `laptop1`, `laptop2`) and a standalone tracked `tests/nspawn/federation_chaos.py` driver exposed as an opt-in Linux flake output under `legacyPackages.<linux-system>.tests.federation-nspawn` (run via `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn` or `x86_64-linux`) rather than default `checks.<linux-system>`.
- **Drivers:** Live verification on an `aarch64-linux` OrbStack NixOS builder (configured with `nixos-test`, `uid-range`, and `devnet` system features) proved a multi-container `runNixOSTest` runs full `ip link set <node>-eth1 down/up`, asymmetric `nft bridge` drop, and `tc qdisc ... netem delay 100ms loss 20%` inside the Nix sandbox's private netns in `5.00s` with zero `sudo`, zero host bridge mutation, zero teardown code, and zero `/dev/kvm` requirement.
  Exposing the chaos suite under opt-in `legacyPackages.<linux-system>.tests.federation-nspawn` (partitioned into `dev/` via `flake.nix` and `dev/flake-module.nix`) instead of `checks.<linux-system>` ensures stock Linux hosts without `uid-range`/`devnet` daemon features still pass `nix flake check` cleanly.
  Because NixOS test `/etc/hosts` populates dual-stack IPv4 and IPv6 addresses, asymmetric `nft bridge` drop rules match `ether type { ip, ip6 }` so IPv6 fallback never bypasses a partition rule.

### Alternatives Considered

- **Wire `federation-nspawn` into default `checks.<linux-system>`:** Rejected because `pkgs.testers.runNixOSTest` (`containers.<name>`) requires `uid-range` and `devnet` Nix daemon features that are absent on stock Linux hosts, which would break default `nix flake check` where those features are not enabled.
- **Custom Rust `src/bin/federation_nspawn_e2e/` binary managing host bridges and `systemd-nspawn --ephemeral`:** Rejected for MVP because Tier 1 `pkgs.testers.runNixOSTest` (`containers.<name>`) already handles container lifecycle, private netns isolation, and teardown with zero custom root plumbing; host-level `systemd-nspawn` with `--bind=/dev/net/tun --capability=CAP_NET_ADMIN` remains available if Phase 2 adds interactive debugging or real `headscale` + `tailscaled` E2E containers.
- **QEMU-backed `testers.runNixOSTest` (`nodes`):** Rejected for local Apple Silicon OrbStack workflows because QEMU without nested `/dev/kvm` falls back to slow software emulation and adds multi-minute boot overhead per run.
- **In-process Rust HTTP mock tests only:** Rejected as the sole verification tier because loopback mock sockets cannot catch real systemd packaging issues, kernel TCP stall/reset behavior under `nft` asymmetric drops, `tc netem` packet loss, or `SIGKILL` SQLite WAL recovery across separate OS namespaces.

## Global envelope deduplication key

- **Decision:** Persist a time-ordered UUIDv7 `envelope_id` (`uuid` `1.29.3` with `"v7"` feature, constructed via `Clock` timestamps for deterministic tests) scoped by `origin_node` (`UNIQUE(origin_node, envelope_id)`) alongside `origin_message_id` metadata for sender-side `#id` lookup and log correlation.
- **Drivers:** Unlike bare `(origin_node, origin_seq)`, a per-message UUIDv7 scoped by `origin_node` remains globally unique even when a laptop wipes and recreates `broker.sqlite3` under the same `node.id` (which resets SQLite `AUTOINCREMENT` back to `1`), preserves monotonic B-tree index locality, and prevents cross-node collision attacks by scoping uniqueness per authenticated `origin_node`.

### Alternatives Considered

- **Bare `(origin_node, origin_seq)` using `messages.id`:** Rejected because recreating `broker.sqlite3` on a laptop resets `origin_seq` to `1`, causing peers and relays to silently drop brand-new messages as duplicates of pre-wipe records.
- **`(origin_node, origin_incarnation, origin_seq)` with a persisted DB incarnation UUID:** Viable alternative, but requires an extra SQLite metadata table and three-column composite unique index while offering no operational advantage over a single RFC 9562 UUIDv7 `envelope_id` paired with `origin_node`.

## Relay wake-drain transport

- **Decision:** Run supervised exponential-backoff push from `relay → peer` AND have each peer issue an authenticated `POST /federation/pull` on daemon startup and periodic/reconnect intervals to drain buffered envelopes addressed to its `node.id` in `< 100 ms` on wake.
- **Drivers:** Eliminates 30–60 second backoff waiting when a laptop wakes from sleep and lets a laptop behind asymmetric NAT or outbound-only firewalls still drain buffered relay envelopes without requiring inbound reachability from the relay.

### Alternatives Considered

- **Relay push-only (`relay → laptop` on exponential backoff):** Simpler surface area, but leaves waking laptops waiting up to `max_backoff_ms` for buffered messages and fails whenever a peer can dial the relay outbound without accepting inbound connections from it.
- **Persistent WebSocket or SSE tunnel from every peer to the relay:** Rejected for MVP because stateless authenticated HTTP `POST /federation/ingest` and `POST /federation/pull` reuse existing Axum/Reqwest handlers, avoid long-lived connection-state edge cases across sleep/wake, and are trivial to fault-inject and test.

## OrbStack aarch64-linux NixOS VM preflight

- **Status:** Settled (`orbstack-aarch64-linux-vm-preflight-gate` is `implemented`).
- **Empirical findings:** Verified on an `aarch64-linux` OrbStack NixOS VM (`Linux 7.3.7-orbstack aarch64`, `btrfs` root, no `/dev/kvm`) wired as a macOS remote Nix builder (`nixos-test`, `uid-range`, `devnet`):
  - **Kernel primitives:** `bridge`, `veth`, `nftables` (`inet` and `bridge` hooks), `tc netem` (`sch_netem.ko` auto-loads), `/dev/net/tun`, and `wireguard.ko` all work cleanly.
  - **Pure sandboxed `pkgs.testers.runNixOSTest` (`containers.<name>`):** Verified a 2-container chaos test running `ip link set <node>-eth1 down/up`, asymmetric `nft bridge` drop, and `tc qdisc ... netem delay 100ms loss 20%` inside the Nix sandbox's private netns from macOS via remote builder in `5.00s` with zero `sudo`, zero host bridge mutation, and zero teardown logic.
  - **Host `systemd-nspawn` notes (for optional Phase 2 `/dev/net/tun` / `headscale` runs):** Ephemeral `--boot --ephemeral` reflinks require a `btrfs` parent directory (`/var/tmp`, not `tmpfs`), `--console=pipe`, `--private-users=no`, `chattr -i -R` before cleanup (NixOS immutable `/var/empty`), explicit `PATH=/run/current-system/sw/bin:/usr/bin:/bin` under `systemd-run -M`, and a dedicated `table bridge <run>` under `CONFIG_BRIDGE_NETFILTER=y`; `/dev/net/tun` works via `--bind=/dev/net/tun --property="DeviceAllow=/dev/net/tun rwm" --capability=CAP_NET_ADMIN`.
  - **Dual-stack caution in `runNixOSTest`:** NixOS test `/etc/hosts` populates both IPv4 and IPv6 addresses, so `nft bridge` partition rules must match `ether type { ip, ip6 }` (or force IPv4) to prevent silent IPv6 fallback.
  - **Build & SQLite WAL:** `agentelegraph` `aarch64-linux` built cleanly and SQLite WAL concurrent-write stress passed across `tmpfs`, `btrfs`, and VirtioFS.
