# Development and testing

## Flake checks and formatting

```bash
nix fmt
nix flake check
```

Enter the default development shell with `nix develop` (or `direnv`), or enter the opt-in analysis shell with `nix develop .#analysis` (includes `ast-grep`, `cargo-audit`, `cargo-bloat`, `cargo-deny`, `cargo-llvm-cov`, `cargo-llvm-lines`, `cargo-machete`, and `tokei`).

## Live four-agent integration test

Run a real end-to-end ring relay across Nix-packaged `claude`, `agy`, `codex`, and `opencode` CLIs against an ephemeral local broker and temporary SQLite database:

```bash
nix run .#integration-test
```

Pass `-- --agents claude,codex --keep-temp` to run a subset or preserve per-agent logs and the SQLite database for inspection.

## Declarative multiplexer integration test driver

Run the declarative `plan` -> `apply` -> `verify` -> `teardown` integration suite in an isolated `tmux` server (`agentelegraph-mux-e2e --help`):

```bash
nix run .#mux-integration-test -- --help
nix run .#mux-integration-test -- run --backend tmux --scenario mock
```

## Upstream `agy` workaround retirement canaries

Verify whether tracked upstream Antigravity CLI (`agy`) bugs still reproduce in the installed `agy` binary against an isolated local mock MCP server (`check-agy-workarounds --help`):

```bash
nix run .#check-agy-workarounds -- --dry-run --json
nix run .#check-agy-workarounds -- --check all
```

Exit code `0` means the upstream bugs still reproduce (keep the workarounds), `1` means one or more bugs are fixed (and prints which workaround files can be removed), and `2` means the probe was inconclusive.
