---
state: implemented
needs:
  - idempotency-keys
  - permanent-bot-identities
  - conversation-history-retrieval
  - ack-lease-expiry-and-crash-visibility
  - messaging-acls-and-broadcast-policy
  - activity-and-wait-time-view
touches:
  - README.md
  - config/defaults.yaml
  - config/schema.yaml
  - docs/cli-and-mcp.md
  - docs/multi-bot-workflows.md
  - docs/networking.md
  - nix/crane.nix
  - skills/agentelegraph/SKILL.md
  - src/config/model.rs
  - tests/config_cli.rs
---

# Networking and operator how-to guides

## Observed state

`README.md` lists cross-machine sessions under *Not built yet* with no guidance on linking two machines to one shared broker over Tailscale or raw WireGuard.
`docs/` documents harnesses, CLI/MCP basics, and development checks, but contains no practical how-to guide for permanent multi-vendor bot identities, idempotent retries, explicit acknowledgments, messaging ACLs, or activity monitoring, and `ServerConfig.host` comments in `src/config/model.rs` and `config/defaults.yaml` describe `server.host` as loopback-only even though `validate_config` already accepts any valid IPv4 or IPv6 bind address.

## Desired state

- `docs/networking.md` is a concise, high-level wiring guide (not a step-by-step tutorial) that ties the Tailscale and raw WireGuard pieces together for an agent or experienced engineer—seeding the `agentelegraph` wiring (`server.host` + `server.port`, client `config.yaml` / `agentelegraph setup --host` / `mcp-proxy --host`, loopback + `tailscale serve --tcp` vs. direct VPN IP bind, and where the trust perimeter lives) while letting linked official docs (cited by exact visible page title) carry all Tailscale and WireGuard syntax details:

| Topology | High-level `agentelegraph` wiring | Official reference links (exact page titles) |
| --- | --- | --- |
| Loopback-only + tunnel/proxy (recommended) | Keep `agentelegraph serve` on `127.0.0.1:7337`, expose via `tailscale serve --bg --tcp 7337 tcp://127.0.0.1:7337` (or SSH `-L`), and point secondary hosts at the broker host's tailnet IP and port—avoiding boot-order races and keeping `agentelegraph` off network interfaces while enforcing Tailscale Grants. | [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve), [tailscale serve command](https://tailscale.com/docs/reference/tailscale-cli/serve), [Grants](https://tailscale.com/docs/features/access-control/grants), [Grant examples](https://tailscale.com/docs/reference/examples/grants) |
| Direct VPN interface bind | Bind `server.host` directly to the Tailscale (`100.x.y.z`) or raw WireGuard (`10.x.y.z`) IP and point secondary hosts' `server.host` at that VPN IP, relying on Tailscale Grants or WireGuard `AllowedIPs` cryptokey routing. | [Grants](https://tailscale.com/docs/features/access-control/grants), [Quick Start](https://www.wireguard.com/quickstart/), [Cryptokey Routing](https://www.wireguard.com/#cryptokey-routing) |

- `docs/networking.md` states the explicit security boundary: network-layer Tailscale Grants or WireGuard peer keys form the host-to-host trust perimeter, with no application-layer TLS or bearer auth in the broker.
- `src/config/model.rs` and `config/defaults.yaml` describe `server.host` accurately as a loopback or private VPN interface IPv4/IPv6 bind address.
- `docs/multi-bot-workflows.md` provides concise, task-oriented how-to recipes covering:
  - **Permanent identities and vendor switches:** configuring `sessions.identities` via `secret_env` / `secret_file` and switching a bot across harnesses (`claude-code` -> `codex`) while pulling prior thread history via `agentelegraph messages` or `register.include_recent_messages`.
  - **Idempotency and explicit acknowledgments:** sending idempotent requests (`idempotency_key`), reporting recipient progress (`ack_message` / `agentelegraph ack` for `accepted`, `started`, `finished`, `failed`), inspecting status (`agentelegraph status --message`), and opting into crash-visible leases (`require_ack`, `ack_timeout_seconds`, `messages.redeliver_on_ack_timeout`).
  - **Additive messaging grants and identity roles:** authoring `sessions.identities.<name>.roles`, `policy.enforce`, and purely additive `policy.grants` (`from`, `to`, `broadcast: true`).
  - **Live activity monitoring:** inspecting peer conversations, waiting requests, and elapsed wait durations with `agentelegraph activity`.
- `README.md`, `docs/cli-and-mcp.md`, and `skills/agentelegraph/SKILL.md` link both guides in the `Documentation` table, update *Features* and *Not built yet*, and reflect every added CLI subcommand, flag, config key, and MCP field (one sentence per line, zero private repo names, local home paths, or hostnames).
- Automated tests in `tests/config_cli.rs` validate the documented `sessions.identities`, `messages`, and `policy` YAML snippets from `docs/multi-bot-workflows.md` and `docs/networking.md` through `agentelegraph config check` and verify documented CLI subcommands and flags against the compiled `agentelegraph` binary so docs stay strictly in sync with schema and CLI behavior.

## Transition

1. Update the `server.host` comment in `src/config/model.rs` and `config/defaults.yaml` (regenerating `config/schema.yaml` if schema descriptions change).
2. Write concise, high-level `docs/networking.md` (not a step-by-step tutorial) seeding an agent or experienced engineer with the `agentelegraph` wiring (`server.host` + `server.port`, loopback + `tailscale serve --bg --tcp 7337 tcp://127.0.0.1:7337` / SSH `-L` vs. direct VPN IP bind, and where the network-layer trust perimeter lives) and linking [Grants](https://tailscale.com/docs/features/access-control/grants), [Grant examples](https://tailscale.com/docs/reference/examples/grants), [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve), [tailscale serve command](https://tailscale.com/docs/reference/tailscale-cli/serve), [Quick Start](https://www.wireguard.com/quickstart/), and [Cryptokey Routing](https://www.wireguard.com/#cryptokey-routing) by exact page title for Tailscale/WireGuard syntax details.
3. Write `docs/multi-bot-workflows.md` with copy-pasteable recipes for permanent identities, vendor handoffs and history retrieval, idempotent retries, explicit ack and lease expiry, ACLs/broadcast policy, and `agentelegraph activity`.
4. Update `README.md`, `docs/cli-and-mcp.md`, and `skills/agentelegraph/SKILL.md`, add config-validation and CLI-flag parity tests in `tests/config_cli.rs` exercising the documented YAML snippets and commands, and verify Markdown hygiene and `nix flake check`.
