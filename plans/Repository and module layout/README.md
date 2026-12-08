# Repository and module layout

This plan reorganizes the entire `agentelegraph` repository (`src/`, `plugins/`, `tests/`, `tools/`, and `nix/`) into a deep, single-responsibility nested directory tree so anyone running `tree` immediately sees the full architecture and parallel pull requests stop colliding in monolithic files.
Every leaf is a self-contained, behavior-preserving pull request that preserves public Rust re-exports (`pub use`), Nix flake outputs, and verification checks.

## Target architecture tree

```text
agentelegraph/
├── config/
│   ├── defaults.yaml                 # Shipped configuration defaults
│   └── schema.yaml                   # Generated JSON Schema
├── migrations/                       # Ordered SQLite DDL migrations
├── nix/
│   ├── modules/
│   │   ├── common-options.nix        # Shared service options and config generation
│   │   ├── darwin.nix                # nix-darwin launchd service module
│   │   ├── home-manager.nix          # Home Manager launchd/systemd service module
│   │   └── launchd-agent.plist.in    # launchd plist template
│   ├── checks/                       # Modular flake check definitions
│   └── harness-permissions.nix       # Declarative harness allow-list export
├── plugins/
│   ├── harnesses/                    # Client harness plugins (bundled)
│   │   ├── antigravity/
│   │   ├── claude/
│   │   ├── codex/
│   │   └── opencode/
│   ├── multiplexers/                 # Reserved for bundled mux plugins (plans/Plugins)
│   └── storage/                      # Reserved for storage plugin fixtures/adapters
├── src/
│   ├── core/                         # Pure domain logic (zero I/O)
│   │   ├── model/                    # ids, session, message, delivery
│   │   ├── state.rs                  # Pure reference BrokerState machine
│   │   ├── filter.rs                 # Recipient matching and globs
│   │   ├── harness.rs                # Harness enum and metadata
│   │   └── display/                  # Terminal formatting (owned by refactoring plan)
│   ├── broker/                       # Live broker orchestration
│   │   ├── service.rs                # BrokerService wiring and lifecycle
│   │   ├── auth.rs                   # Session secret & wait authorization
│   │   ├── register.rs               # Registration and reclamation
│   │   ├── send.rs                   # Direct and filtered dispatch
│   │   ├── wait.rs                   # Blocking wait and drain
│   │   ├── cancel.rs                 # Waiter cancellation
│   │   ├── hub.rs                    # In-process WakeupHub
│   │   └── tests/                    # Broker unit tests
│   ├── storage/                      # Persistence boundary
│   │   ├── mod.rs                    # BrokerStore / StorageBackend boundary
│   │   └── sqlite/                   # mod, migrations, sessions, messages
│   ├── protocol/                     # Wire DTOs (http, mcp)
│   ├── server/                       # Axum HTTP & rmcp Streamable HTTP server
│   ├── client/                       # HTTP client for CLI and hooks
│   ├── channels/                     # SSE channel registry
│   ├── config/                       # mod, model, env, merge, provenance, schema, validate, tests
│   ├── hooks/                        # Per-harness hook implementations
│   │   ├── antigravity/              # mod, client, state_cache, session_start, pre/post_register, prompt_submit
│   │   ├── claude/                   # mod, secrets, pre_register, post_register, post_wait, prompt_submit
│   │   ├── codex.rs                  # Codex session checks
│   │   └── timing.rs                 # Hook timing and wait-turn budget
│   ├── launch/                       # Harness launch orchestration
│   │   ├── pty/                      # mod, state_machine, io
│   │   ├── inputs.rs                 # CLI/config input normalization
│   │   ├── prompt.rs                 # Interactive session-name prompting
│   │   ├── mux_title.rs              # Multiplexer title sync seam
│   │   ├── stream_matcher.rs         # PTY stream pattern matcher
│   │   └── exit_banner.rs            # Exit summary banner
│   ├── cli/                          # Thin CLI subcommand dispatchers
│   │   ├── hook/                     # mod, stdin, claude, antigravity, codex
│   │   └── <subcommand>.rs           # One focused module per subcommand
│   ├── setup/                        # Harness setup helpers
│   ├── util/                         # Shared pure utilities (ansi, xdg)
│   └── bin/                          # Standalone Rust binaries
│       ├── check_agy_workarounds/    # Upstream agy workaround canaries
│       ├── mux_e2e/                  # Pure-Rust mux-e2e driver (replaces tools/)
│       └── live_agents_test.rs       # Live multi-agent test runner
└── tests/
    ├── fixtures/
    │   ├── launch/                   # Launch CLI mock stubs (shell)
    │   ├── mux/                      # cmux/tmux/live-verify test fixtures
    │   └── agy/                      # Antigravity workaround canary mocks (shell)
    └── *.rs                          # Integration test suites
```

## Execution order

All seven pull requests touch disjoint directory domains and can proceed in parallel without blocking each other.

```mermaid
flowchart LR
  hooks["hooks-and-cli-hook-nesting (src/hooks, src/cli/hook)"]
  broker["broker-and-storage-nesting (src/broker, src/storage/sqlite)"]
  config["config-and-core-model-nesting (src/config, src/core/model)"]
  launch["launch-and-cli-nesting (src/launch/pty, src/launch, src/cli)"]
  plugins["plugins-and-fixtures-layout (plugins/harnesses, tests/fixtures)"]
  nix["nix-module-and-checks-layout (nix/modules, nix/checks)"]
  mux_e2e["mux-e2e-rust-rewrite (src/bin/mux_e2e replacing tools/)"]
```

See [_0-overview.md](_0-overview.md) for measured file sizes, git churn hotspots, non-goals, and acceptance checks.
