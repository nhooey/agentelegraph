# Networking

Run one shared `agentelegraph` broker across multiple machines over Tailscale or raw WireGuard by pairing `server.host` and `server.port` with network-layer access control.

## Topologies

| Topology | `agentelegraph` wiring | Official references |
| --- | --- | --- |
| Loopback-only + tunnel/proxy (recommended) | Keep `agentelegraph serve` on `127.0.0.1:7337`, expose it with `tailscale serve --bg --tcp 7337 tcp://127.0.0.1:7337` (or SSH `-L`), and point secondary hosts at the broker host's tailnet IP and port (or forwarded `127.0.0.1:7337`). | [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve), [tailscale serve command](https://tailscale.com/docs/reference/tailscale-cli/serve), [Grants](https://tailscale.com/docs/features/access-control/grants), [Grant examples](https://tailscale.com/docs/reference/examples/grants) |
| Direct VPN interface bind | Bind `server.host` directly to the broker host's Tailscale (`100.x.y.z`) or raw WireGuard (`10.x.y.z`) IPv4/IPv6 address and point secondary hosts' `server.host` at that VPN IP. | [Grants](https://tailscale.com/docs/features/access-control/grants), [Quick Start](https://www.wireguard.com/quickstart/), [Cryptokey Routing](https://www.wireguard.com/#cryptokey-routing) |

## Security boundary

> [!IMPORTANT]
> Network-layer Tailscale Grants or WireGuard peer keys (`AllowedIPs` cryptokey routing) form the host-to-host trust perimeter.
> `agentelegraph` intentionally implements no application-layer TLS, mTLS, or bearer authentication on its HTTP/MCP listener; never bind `server.host` to `0.0.0.0` or a public interface.

Inside that host-to-host perimeter, HTTP middleware enforces fail-closed `Host` and `Origin` checks (`server.allowed_hosts` and `server.allowed_origins`), `POST /waiters/cancel` requires `session_secret` (for scoped cancellation) or an opt-in operator admin token (`server.admin_token_env` / `server.admin_token_file` for `all: true`), and per-session `session_secret` authentication, pre-provisioned `sessions.identities`, and additive `policy.grants` enforce session-level identity and messaging boundaries; see [Multi-bot workflows](multi-bot-workflows.md).
Remote-HTTPS-only clients such as `ChatGPT.app` and `Grok Bot` sit outside this local loopback and private-VPN perimeter; see [Harnesses and launching](harnesses.md#capabilities-matrix).

## Loopback-only + tunnel or proxy (recommended)

Keep the broker bound to loopback on the broker host so `agentelegraph serve` never binds a network interface and never hits boot-order races when a VPN interface comes up after `launchd` or `systemd`.

On the broker host (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`), add any Tailscale MagicDNS hostname or VPN IP clients will send in the HTTP `Host` header to `server.allowed_hosts` (and keep `server.allowed_origins: []` unless explicitly allowing browser origins):

```yaml
server:
  host: "127.0.0.1"
  port: 7337
  allowed_hosts: ["broker.tailnet.ts.net", "100.64.0.10"]
  allowed_origins: []
```

Expose the loopback socket to authorized tailnet peers with Tailscale Serve (or forward it over SSH when not using Tailscale):

```bash
tailscale serve --bg --tcp 7337 tcp://127.0.0.1:7337
```

```bash
ssh -N -L 7337:127.0.0.1:7337 <broker-host>
```

Restrict which tailnet nodes may reach TCP port `7337` on the broker host using Tailscale [Grants](https://tailscale.com/docs/features/access-control/grants) and [Grant examples](https://tailscale.com/docs/reference/examples/grants).

## Direct VPN interface bind

`server.host` accepts any valid IPv4 or IPv6 address, including a private Tailscale (`100.x.y.z`) or raw WireGuard (`10.x.y.z`) interface address.
Ensure the VPN interface and address are up before starting `agentelegraph serve` (or configure your service supervisor to restart on bind failure).

On the broker host (`$XDG_CONFIG_HOME/agentelegraph/config.yaml`) using a WireGuard interface IP (requests matching `server.host` or loopback are allowed automatically; list any extra DNS hostnames under `server.allowed_hosts`):

```yaml
server:
  host: "10.100.0.1"
  port: 7337
  allowed_hosts: ["broker.wg.internal"]
```

Or pass the bind address directly on the CLI:

```bash
agentelegraph serve --host 10.100.0.1 --port 7337
```

Restrict peer reachability on raw WireGuard with peer public keys and `AllowedIPs` ([Quick Start](https://www.wireguard.com/quickstart/), [Cryptokey Routing](https://www.wireguard.com/#cryptokey-routing)).

## Secondary host wiring

Point every CLI subcommand, harness setup, and `mcp-proxy` instance on a secondary host at the broker's tailnet or WireGuard IP by setting `server.host` and `server.port` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml` (omit this override when forwarding to local `127.0.0.1:7337` over SSH `-L`):

```yaml
server:
  host: "100.64.0.10"
  port: 7337
```

The same values can also be supplied via `AGENTELEGRAPH__SERVER__HOST` / `AGENTELEGRAPH__SERVER__PORT` or per-command flags when generating client configs or running the reconnect proxy:

```bash
agentelegraph setup --host 100.64.0.10 --port 7337
agentelegraph mcp-proxy --host 100.64.0.10 --port 7337
agentelegraph status --host 100.64.0.10 --port 7337
```

Validate any configuration file before restarting the broker or clients with `agentelegraph config check`.

## Multi-machine store-and-forward federation

Run an independent `agentelegraph` daemon on each host so local sessions never stall during laptop sleep or WAN partitions while `session@node` sends forward durably through each host's SQLite `federation_outbox`.
When `node.id` is unset and `federation.mode` is `disabled` (the defaults), `agentelegraph` stays strictly single-broker with zero federation routes mounted.

### Federation topologies

| Topology | `agentelegraph` wiring | Offline behavior |
| --- | --- | --- |
| Direct peer-to-peer (`federation.mode: peer`) | Assign each machine a DNS-label `node.id`, configure `federation.peers.<peer>` with the peer's private Tailscale or WireGuard base URL and `secret_env` or `secret_file`, and address remote sessions as `session@node`. | Messages commit to local SQLite (`queued_for_peer`) and forward automatically with bounded backoff once both peers are reachable at the same time. |
| Relay-assisted (`federation.mode: relay`) | Run an always-on daemon with `federation.mode: relay`, mark that relay `trusted_relay: true` with explicit `relay_for_nodes` on each peer, and set `federation.default_relay` or per-peer `via`. | Direct delivery runs first and falls back immediately to the relay (`202 Accepted`), bridging strictly disjoint laptop sleep windows via startup and periodic `POST /federation/pull` drains. |

Example peer configuration (`laptop1`) combining direct Tailscale delivery with an always-on relay fallback:

```yaml
server:
  host: "100.64.0.11"
  port: 7337
  allowed_hosts: ["laptop1.tailnet.ts.net"]
  allowed_origins: []

node:
  id: "laptop1"

federation:
  mode: "peer"
  default_relay: "relay"
  peers:
    relay:
      url: "http://relay.tailnet.ts.net:7337"
      secret_file: "/run/agentelegraph-secrets/relay.secret"
      trusted_relay: true
      relay_for_nodes: ["laptop2"]
    laptop2:
      url: "http://laptop2.tailnet.ts.net:7337"
      secret_file: "/run/agentelegraph-secrets/laptop2.secret"
      via: "relay"
```

Example always-on relay configuration (`relay`) buffering envelopes without writing to local `messages`:

```yaml
server:
  host: "100.64.0.10"
  port: 7337
  allowed_hosts: ["relay.tailnet.ts.net"]
  allowed_origins: []

node:
  id: "relay"

federation:
  mode: "relay"
  peers:
    laptop1:
      url: "http://laptop1.tailnet.ts.net:7337"
      secret_file: "/run/agentelegraph-secrets/laptop1.secret"
    laptop2:
      url: "http://laptop2.tailnet.ts.net:7337"
      secret_file: "/run/agentelegraph-secrets/laptop2.secret"
```

### Federation security perimeter

> [!IMPORTANT]
> Tailscale Grants or WireGuard `AllowedIPs` cryptokey routing remain the encrypted host-to-host transport perimeter for federation traffic.
> Never expose `POST /federation/ingest`, `POST /federation/pull`, or `POST /federation/pull/ack` on `0.0.0.0` or an untrusted public network.

- **Per-peer env or file secrets:** Configure every peer secret strictly via `secret_env` or `secret_file` (never inline YAML or `/nix/store` paths); inbound `/federation/*` requests authenticate `X-Agentelegraph-Node-Id` plus `Authorization: Bearer <secret>` in constant time and reject invalid peers with `401 Unauthorized`.
- **Origin anti-spoofing:** Destination and relay daemons reject forged `origin_node` values (outside an explicitly configured `trusted_relay: true` peer's `relay_for_nodes`), forged `_broker` senders, nested `@` sender IDs, and reserved `agentelegraph.*` metadata with `403 Forbidden`.
- **Authoritative destination `policy.grants`:** Each receiving host evaluates its own `policy.grants` against canonical `from_session@from_node` → `to_session` before touching storage or seeding dormant `wake_command` identities, returning non-disclosing `403 Forbidden` rejections that the sender's forwarder dead-letters immediately without retry loops.
- **Idempotent deduplication:** Every federated envelope carries an origin-scoped UUIDv7 `envelope_id` (`UNIQUE(origin_node, envelope_id)`), so retries across network drops or relay replays commit at most once and never trigger duplicate wakeups.

### Partition semantics

- **Local outbox commit (`queued_for_peer`):** `POST /messages/send` targeting `session@node` commits atomically into local SQLite (`delivery_state: "queued_for_peer"` plus a `federation_outbox` row) and wakes the supervised per-peer forwarder asynchronously without blocking on WAN round-trips.
- **Honest awareness and alerts:** `query`, `caller_awareness`, and unread alerts report `queued_for_peer` until the destination node confirms ingest (`pending`) and the recipient drains (`delivered`).
- **Local versus remote `revoke`:** Revoking a pre-handoff `queued_for_peer` message cancels atomically on the origin (`remote_revoke_queued: false`), while revoking after relay or destination handoff enqueues a durable best-effort `revoke` tombstone (`remote_revoke_queued: true`) that reconciles honestly to `delivered` if the recipient drained first.
- **Reverse `delivery_receipt` and `ack` sync:** Recipient drains and `ack` transitions (`accepted`, `started`, `finished`, `failed`) sync back to the origin node via reverse outbox envelopes, and `ack_deadline_at_ms` leases start only after confirmed remote delivery so sleeping peers do not trigger false ack expirations.

### Multi-node container chaos verification

An opt-in pure sandboxed NixOS `systemd-nspawn` test suite (`dev/tests/federation-nspawn.nix` + `tests/nspawn/federation_chaos.py`) boots three isolated containers (`relay`, `laptop1`, `laptop2`) inside a private Nix sandbox network namespace with zero `sudo` or host bridge mutation.
It is exposed under `legacyPackages.<linux-system>.tests.federation-nspawn` rather than default `checks.<linux-system>` so stock Linux hosts without `uid-range` and `devnet` Nix daemon features still pass `nix flake check` cleanly.

Run the full six-scenario chaos suite natively on Linux (or from macOS via a Linux Nix remote builder advertising `nixos-test`, `uid-range`, and `devnet` system features):

```bash
nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn --no-link --print-build-logs
nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn-go --no-link --print-build-logs
```

On `x86_64-linux` hosts or builders, substitute `x86_64-linux` for `aarch64-linux`.

- **Direct send, reply, wake, and reverse `ack`:** Verifies offline `wake_command` execution, live parked waiter wakeup, cross-node replies, and `accepted` → `started` → `finished` reverse `ack` sync.
- **Hard partition (`ip link down`) and guaranteed local `revoke`:** Drops container `veth` links, verifies `queued_for_peer` and `caller_awareness`, cancels one message locally before handoff, restores connectivity, and confirms only the non-revoked message arrives.
- **Disjoint laptop sleep windows via `relay`:** Alternates `laptop1-eth1` and `laptop2-eth1` links with zero simultaneous uptime to verify relay custody, pull drain, and buffered reverse `delivery_receipt` and `ack` convergence.
- **Asymmetric `nft bridge` drop and `tc netem` loss/delay:** Injects `tc netem delay 100ms loss 20%` and dual-stack `nft bridge` (`ether type { ip, ip6 }`) response drops after destination commit to verify exact once-only deduplication under retries.
- **`SIGKILL` crash idempotency:** Kills all three `agentelegraph.service` daemons mid-transfer, restarts them, and verifies durable recovery with zero message loss or duplicates.
- **Rogue-node spoofing and destination policy denial:** Submits forged `origin_node`, `_broker`, reserved `agentelegraph.*` metadata, invalid tokens, and unauthorized senders against `laptop2`, asserting fail-closed rejections, zero rows written, and single-attempt dead-lettering without retry loops.

## Embedded NATS Leaf Nodes (Go broker)

`agentelegraph-go` replaces the HTTP outbox worker with an embedded in-process NATS JetStream server (`nats-server/v2`) using Leaf Nodes when `federation.mode` is `peer` or `relay` (or when the local `event_log.sinks.nats` sink is enabled).
When both `federation.mode: disabled` and `event_log.sinks.nats.enabled: false` hold, the embedded NATS server does not start, opens zero sockets, and creates zero JetStream directories.

| Setting | Purpose | Default |
| --- | --- | --- |
| `federation.nats.leaf_port` | TCP port accepting inbound NATS Leaf Node connections (`1..=65535`). | `7422` |
| `federation.nats.store_dir` | `0700` runtime directory holding JetStream `FileStorage` streams (`FED_OUT`, `FED_RELAY`, and optional `AG_EVENTS`). | `~/.local/share/agentelegraph/nats` |
| `federation.nats.max_bytes` | Maximum retained bytes per federation JetStream stream (`>= 1`). | `268435456` |
| `federation.nats.dup_window_seconds` | JetStream `MsgID` deduplication window in seconds (`>= 1`). | `120` |
| `federation.peers.<node>.leaf_url` | Optional explicit `nats://host:port` or `tls://host:port` dial URL (no embedded credentials, path, query, or fragment); derived from `url` host + `leaf_port` when omitted. | `null` |

- **Subject-prefix ACLs:** Each configured peer authenticates with its `secret_env` or `secret_file` credential and may publish only under `ag.fed.<peer_node>.>` (plus allow-listed `relay_for_nodes` exclusively for `trusted_relay: true` peers), while `ag.events.>` stays strictly local.
- **Read-only status endpoint:** `GET /federation/status` reports embedded NATS liveness, JetStream stream counts (`fed_out_messages`, `fed_relay_messages`), and per-peer connectivity and dead-letter counters without exposing peer secrets.
- **NixOS firewall:** Enabling `services.agentelegraph.openFirewall = true` opens both `services.agentelegraph.port` and, when federation is enabled, `services.agentelegraph.federation.nats.leafPort`.

## Opt-in embedded `tsnet` and Tailscale Grants

`agentelegraph-go` supports opt-in userspace Tailscale networking via embedded `tsnet` (`tailscale.enabled: true`) without requiring `CAP_NET_ADMIN`, `/dev/net/tun`, or root privileges.
When `tailscale.enabled` is `false` (the default), zero `tsnet` state is initialized and zero network contact is made with any Tailscale control plane.

```yaml
tailscale:
  enabled: true
  hostname: "broker-node"
  state_dir: "/var/lib/agentelegraph/tsnet"
  auth_key_file: "/run/agentelegraph-secrets/ts-auth.key"
  serve_tls: true
  grant_capability: "example.com/cap/agentelegraph"
```

- **Runtime-only auth keys:** Supply Tailscale auth keys exclusively through `tailscale.auth_key_env` or `tailscale.auth_key_file` outside `/nix/store` (never inline YAML).
- **Tailscale Grants enforcement:** Setting `tailscale.grant_capability` requires tailnet callers on HTTP/MCP and NATS Leaf Node listeners to carry that capability in Tailscale `PeerCapMap`, rejecting unauthorized tailnet nodes fail-closed.
- **Systemd hardening:** On NixOS, `services.agentelegraph.tailscale.enabled = true` appends `"AF_NETLINK"` to `RestrictAddressFamilies` (required by `tsnet` interface monitoring) while keeping `AF_NETLINK` blocked when disabled and preserving `CapabilityBoundingSet = ""` and `PrivateDevices = true`.

## Append-only CloudEvents 1.0 event-log sinks

`agentelegraph-go` can emit downstream-agnostic [CloudEvents 1.0](https://cloudevents.io/) records for broker lifecycle, message delivery, acknowledgment, policy denial, and federation transitions through three independent sinks.
By default, `event_log.enabled` is `false` and `event_log.include_body` is `false` (emitting `body_bytes` and `body_sha256` without raw message bodies unless explicitly opted in).

| Sink | Configuration | Behavior |
| --- | --- | --- |
| Rotating file | `event_log.sinks.file` (`enabled`, `path`, `max_size_mb`, `max_backups`, `max_age_days`) | Appends single-line CloudEvents 1.0 NDJSON records to a `0600` rotating file (`best_effort` buffered or `sync_file` synchronous flush). |
| Standard output | `event_log.sinks.stdout.enabled` | Streams single-line CloudEvents 1.0 NDJSON records to stdout for log shippers or external pipelines. |
| Embedded JetStream | `event_log.sinks.nats` (`enabled`, `stream`, `max_age_hours`, `max_bytes`) | Publishes CloudEvents 1.0 records into the local JetStream stream (`AG_EVENTS` by default) for independent local consumers without coupling the broker to any specific downstream store. |
