---
state: implemented
needs:
  - dual-binary-black-box-wire-conformance-suite
touches:
  - nix/modules/common-options.nix
  - nix/modules/nixos.nix
  - nix/nspawn/federation-nodes.nix
  - dev/checks/modules.nix
  - dev/tests/federation-nspawn.nix
  - dev/flake-module.nix
  - tests/nspawn/federation_chaos.py
  - docs/networking.md
observed-commit: a30e16b
---

# Live mux agent and nspawn chaos integration parity

## Observed state

`nix/modules/common-options.nix`, `nix/modules/nixos.nix`, `nix/nspawn/federation-nodes.nix`, `dev/tests/federation-nspawn.nix`, and `tests/nspawn/federation_chaos.py` wire only the Rust `agentelegraph` binary and Plan 17's HTTP/SQLite `federation_outbox` probes (`read_outbox_rows`, port `7337` `nft bridge` drop, and raw HTTP `/federation/ingest` spoofing), with no Nix options for `federation.nats`, `tailscale`, or `eventLog`.

## Desired state

- `nix/modules/common-options.nix`, `nix/modules/nixos.nix`, and `dev/checks/modules.nix` expose validated `federation.nats`, optional per-peer `federation.peers.<node>.leafUrl` (`nats://`/`tls://` without credentials, query, or fragment), `tailscale` (runtime-only `authKeyEnv`/`authKeyFile`, zero `/nix/store` secrets), and `eventLog` options; `nix/modules/nixos.nix` conditionally appends `"AF_NETLINK"` to `RestrictAddressFamilies` only when `services.agentelegraph.tailscale.enabled` is `true` (required by Linux `tsnet` `netmon` / `net.Interfaces()`, keeping `AF_NETLINK` blocked when disabled, with zero `CAP_NET_ADMIN` or `/dev/net/tun` required), and `openFirewall` opens `federation.nats.leafPort` when federation is enabled.
- `nix/nspawn/federation-nodes.nix`, `dev/tests/federation-nspawn.nix`, and `tests/nspawn/federation_chaos.py` accept a `transport` parameter (`"http"` for Rust `legacyPackages.<linux-system>.tests.federation-nspawn`, `"nats"` for Go `legacyPackages.<linux-system>.tests.federation-nspawn-go`) selecting between Plan 17's SQLite/port-`7337`/HTTP-ingest probes and Go's `GET /federation/status`/port-`7422`/NATS-spoofing probes so Rust `federation-nspawn` stays green throughout coexistence while all six kernel fault-injection scenarios (`ip link down`, disjoint sleep via `relay`, `nft bridge` + `tc netem` dedup, `SIGKILL` crash recovery across SQLite WAL + JetStream FileStorage, and spoofing/policy denial) run 100% offline (`tailscale.enabled = false`) against Go.
- `dev/flake-module.nix` exposes `legacyPackages.<linux-system>.tests.federation-nspawn-go` invoking `dev/tests/federation-nspawn.nix` with `package = agentelegraph-go` and `transport = "nats"` (staying outside default `checks.<linux-system>`), while `mux-integration-test` (`tmux`) and `integration-test` run cleanly against the Go binary with tracked `plugins/*`.

### Check

- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn-go --no-link --print-build-logs` and unchanged Rust `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn --no-link --print-build-logs` both pass all six chaos scenarios inside the pure offline Nix sandbox with zero `sudo` or Tailscale control-plane contact.
- `nix flake check` passes all module evaluation assertions across Home Manager, Darwin, and NixOS (`dev/checks/modules.nix`, including conditional `AF_NETLINK` presence only when `tailscale.enabled = true`) and `plugin-proxy-wiring` checks against `agentelegraph-go`.
- `nix run .#mux-integration-test` (targeted at `agentelegraph-go` in `tmux`) passes end to end, and `docs/networking.md` documents embedded NATS Leaf Nodes, opt-in `tsnet`, and event-log sinks.

## Transition

1. Extend `nix/modules/common-options.nix`, `nix/modules/nixos.nix`, and `dev/checks/modules.nix` with `federation.nats`, `federation.peers.<node>.leafUrl`, `tailscale` (plus conditional `"AF_NETLINK"` in `RestrictAddressFamilies`), `eventLog` options, and negative secret-in-store assertions.
2. Parameterize `nix/nspawn/federation-nodes.nix`, `dev/tests/federation-nspawn.nix`, and `tests/nspawn/federation_chaos.py` by `transport` (`"http"` vs. `"nats"`) and wire `legacyPackages.<linux-system>.tests.federation-nspawn-go` alongside Rust `federation-nspawn`.
3. Run both `federation-nspawn-go` and Rust `federation-nspawn` on the OrbStack `aarch64-linux` builder, run `mux-integration-test` against `agentelegraph-go`, verify `nix flake check`, and update `docs/networking.md`.
