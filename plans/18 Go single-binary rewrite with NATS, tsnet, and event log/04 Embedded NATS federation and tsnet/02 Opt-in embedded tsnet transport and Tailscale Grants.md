---
state: implemented
needs:
  - embedded-nats-jetstream-leaf-node-federation-engine
touches:
  - config/go-extensions.yaml
  - config/go-extensions.schema.yaml
  - internal/config/
  - internal/tailnet/
  - internal/natsfed/
  - internal/server/
  - nix/go.nix
observed-commit: a30e16b
---

# Opt-in embedded tsnet transport and Tailscale Grants

## Observed state

`docs/networking.md` relies on an external `tailscaled` daemon, `tailscale serve`, or host WireGuard binds with static HTTP `Host` allow-lists and no in-process `tsnet` node, `WhoIs` peer identity inspection, or Tailscale Grants capability evaluation.
Live verification confirmed `tailscale.com/tsnet` (`v1.106.7`) adds ~23–37 MB uncompressed unless pruned with `ts_omit_*` feature tags, and `nats-server` `v2.15.4` lacks custom `net.Listener`/`NetDial` hooks on `LeafNodeOpts`/`RemoteLeafOpts`.

## Desired state

- `config/go-extensions.yaml` and `config/go-extensions.schema.yaml` define an opt-in `tailscale:` block (`enabled: false`, `hostname`, `state_dir`, `auth_key_env`/`auth_key_file` strictly mutually exclusive with zero inline keys, `ephemeral`, `control_url`, `serve_http`, `serve_tls`, `grant_capability`) that performs zero Tailscale initialization or network calls when `enabled: false` while leaving shared `config/{defaults,schema}.yaml` untouched for Rust coexistence.
- `internal/tailnet/` isolates `tailscale.com/tsnet` (`v1.106.7`) behind a `TailnetProvider` interface with Go build tags (`//go:build !notsnet` vs. `//go:build notsnet`), and `nix/go.nix` compiles the default `agentelegraph-go` binary with upstream `ts_omit_*` tags (`ts_omit_ssh,ts_omit_taildrop,ts_omit_webclient,ts_omit_aws,ts_omit_kube,ts_omit_bird,ts_omit_capture,ts_omit_drive,ts_omit_tap,ts_omit_portmapper,ts_omit_wakeonlan,ts_omit_syspolicy,ts_omit_desktop_sessions`) alongside an optional `-tags notsnet` `packages.<system>.agentelegraph-slim` build.
- When `tailscale.enabled: true`, `agentelegraph serve` mounts optional tailnet HTTP/MCP listeners via `tsSrv.Listen` or `tsSrv.ListenTLS` alongside local loopback `127.0.0.1:7337`, inspects inbound callers with `LocalClient.WhoIs`, and enforces optional Tailscale Grants (`tailcfg.PeerCapMap` capability matching) additively with `policy.grants`.
- For federated NATS Leaf Nodes over `tsnet`, embedded `nats-server` binds `LeafNodeOpts` exclusively to `127.0.0.1:0`, inbound `tsSrv.Listen("tcp", ":<leaf_port>")` connections authenticate via `WhoIs` + `PeerCapMap` before splicing to the loopback leaf port, and outbound tailnet remotes dial through supervised per-peer `127.0.0.1:0` loopback TCP forwarders calling `tsSrv.Dial` (zero `nats-server` fork).

### Check

- `go test -race ./internal/tailnet/...` and `go test -tags notsnet -race ./internal/tailnet/...` pass, proving `WhoIs`/`PeerCapMap` fail-closed authorization, loopback splice lifecycle/cleanup, env/file `auth_key` validation, and zero network contact when `tailscale.enabled: false`.
- Nix build produces both `agentelegraph-go` (with `ts_omit_*` pruning) and `agentelegraph-slim` (`-tags notsnet`) and records verified binary sizes for `go-cutover-and-rust-retirement-gate`.

## Transition

1. Add the `tailscale:` config section to `config/go-extensions.yaml`, `config/go-extensions.schema.yaml`, and `internal/config/` reusing `SecretSource` for `auth_key_env`/`auth_key_file`.
2. Implement `TailnetProvider`, the `tsnet`-backed implementation (`//go:build !notsnet`), the disabled stub (`//go:build notsnet`), `WhoIs`/`PeerCapMap` policy middleware, and the bounded `127.0.0.1:0` NATS LeafNode inbound/outbound splice bridges in `internal/tailnet/`, wiring startup into `internal/server.RunDaemon`.
3. Wire `ts_omit_*` build tags and `agentelegraph-slim` in `nix/go.nix`, and add unit tests with mock `net.Listener`/`WhoIs` providers verifying offline default behavior and fail-closed Grants checks.
