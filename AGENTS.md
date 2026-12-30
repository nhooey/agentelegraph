# Working on this repository

This repository holds `agentelegraph`, a lightweight local Streamable HTTP MCP broker built as a single `CGO_ENABLED=0` Go binary with `bbolt` storage, tiered compressed archives, embedded NATS JetStream Leaf Node federation, opt-in `tsnet`, and CloudEvents 1.0 event logging for peer-to-peer messaging across interactive AI coding agent sessions from different vendors.

## Layout

- **`flake.nix`:** root Nix flake wiring Go packages, apps, plugins, modular definitions under `nix/`, and the `dev/` partition (checks in `dev/checks/`, formatter via `treefmt-nix`, and dev shell via `numtide/devshell`).
- **`nix/`:** modular Nix definitions (`nix/modules/` for NixOS, Darwin, and Home Manager service modules plus the `launchd` plist template, `nix/go.nix` for `CGO_ENABLED=0` Go builds, `nix/nspawn/` for multi-node federation container topologies, and `nix/harness-permissions.nix` for harness allow-list exports).
- **`cmd/`:** Go entrypoints (`cmd/agentelegraph`, `cmd/agentelegraph-mux-e2e`, `cmd/agentelegraph-live-test`, and `cmd/check-agy-workarounds`).
- **`internal/`:** pure functional core (`internal/core/`), storage and tiered archive (`internal/storage/`), broker runtime and HTTP/MCP server (`internal/broker/`, `internal/server/`, `internal/protocol/`), embedded NATS federation and `tsnet` (`internal/natsfed/`, `internal/tailnet/`), CloudEvents 1.0 event log (`internal/eventlog/`), and CLI/hooks/proxy/PTY launch (`internal/cli/`, `internal/hooks/`, `internal/proxy/`, `internal/launch/`).
- **`plugins/`:** harness plugins under `plugins/antigravity/`, `plugins/claude/`, `plugins/codex/`, `plugins/grok/`, and `plugins/opencode/`.
- **`.agents/skills.yaml`:** project AI skill manifest reconciled into `.agents/skills/` via `agent-skills-nix`.

## Hygiene

- Keep public files, commits, and pull requests free of private repository names and local home-directory paths.
- Write one sentence per line in Markdown files.
- Stage new files before running Nix checks, because Nix evaluates only tracked files.

## Checks

There is no hosted CI.

- `nix fmt`: formats Nix and shell files via `treefmt-nix`.
- `nix flake check`: verifies formatting, Go unit/property/conformance tests (`go-test`, `go-conformance`), `golangci-lint` (`go-lint`), plugin wiring, harness permissions, module evaluations, and CLI dry-run checks.
- `nix run .#mux-integration-test`: runs the declarative multiplexer integration test driver (`agentelegraph-mux-e2e --help`).
- `nix run .#check-agy-workarounds`: runs upstream `agy` workaround retirement canaries (exit `0` still broken, `1` fixed, `2` inconclusive).
- `nix build .#legacyPackages.aarch64-linux.tests.federation-nspawn --no-link --print-build-logs`: runs the opt-in six-scenario `systemd-nspawn` federation chaos suite on Linux.

## Dev shell

Enter the dev shell with `nix develop` (or `direnv`).
Project AI skills are declared in `.agents/skills.yaml` and reconciled into `.agents/skills/` by `direnv` (or manually with `nix run github:nhooey/agent-skills-nix#reconcile`).
