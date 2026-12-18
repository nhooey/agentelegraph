# Changelog

All notable user-facing changes to `agentelegraph` are documented in this file.
Release headings follow Keep a Changelog conventions compatible with `cargo-dist` and `parse-changelog`.

## [0.2.0] - Unreleased

### Added

- Added optional system configuration layering via `--system-config`, `AGENTELEGRAPH_SYSTEM_CONFIG`, or `/etc/agentelegraph/config.yaml`, merged between shipped defaults, sparse user YAML, `AGENTELEGRAPH__*` environment overrides, and CLI flags (`--storage-backend`, `--db-path`) (#169).
- Added plugin alias validation for `plugins.storage.backend` and `plugins.multiplexer.order` with diagnostics naming available aliases (#169).
- Added a legacy configuration bridge mapping deprecated `storage.*` and `launch.sync_*` keys onto canonical `plugins.*` paths with structured deprecation warnings in `agentelegraph config show` and `agentelegraph config check` (#169).

### Changed

- Adopted `humantime` for duration parsing and formatting so `agentelegraph-mux-e2e --checkpoints` accepts compound durations (such as `1m30s` and `500ms`) and rendered display durations format hours and days cleanly while keeping sub-second values in milliseconds (#168).

### Fixed

- Hardened Claude session secret files, Antigravity hook state caches, and registration timing writes with `tempfile`-backed atomic same-filesystem renames, `0o600` file permissions, `sync_all`, and owner-only `0o700` directories (#166).
- Replaced the custom ANSI escape parser with `anstyle-parse` for full VT100 and chunk-split UTF-8 handling in launch stream matchers, and standardized XDG cache and state directory lookup via `etcetera` across macOS and Linux (#167).
- Auto-confirmed the interactive `agy` project-trust prompt in tmux-backed `check-agy-workarounds` canaries and tightened post-push wake filtering so `mcp-push-channel-capability` no longer times out as inconclusive (#171).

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

[0.2.0]: https://github.com/nhooey/agentelegraph/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/nhooey/agentelegraph/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/nhooey/agentelegraph/releases/tag/v0.1.0
