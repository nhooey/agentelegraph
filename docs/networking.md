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
