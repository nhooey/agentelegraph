# Project plans

This directory holds version-controlled declarative plan graphs under `plans/<plan>/`.
Each plan organizes work by domain rather than by task kind, keeping observed reality, timeless desired invariants, and concrete transition steps inside each node.

## Active plans

- [Codebase refactoring and skill compliance](Codebase%20refactoring%20and%20skill%20compliance/README.md): vetted library replacements, shipped display defaults, explicit broker/core/plugin state machines, Rust error and async compliance, and shell/fixture/Nix flake hygiene.
- [Launch UX and startup improvements](Launch%20UX%20and%20startup%20improvements/readme.md): pre-launch session-name collision prompting, end-to-end naming across broker, harness, and multiplexer tabs, Antigravity `SessionStart` title sync, and `flash_lite` relay subagent evaluation.
- [Plugins](Plugins/README.md): general stdio JSON-RPC 2.0 plugin layer, typed `storage` and `multiplexer` capability domains (built-in SQLite + external storage engines; bundled `cmux`/`tmux` extraction + bidirectional detection), unified `plugins:` YAML config, `agentelegraph plugin verify` conformance CLI, and declarative Nix module wiring.
- [Preparatory refactoring before launch UX](Preparatory%20refactoring%20before%20launch%20UX/README.md): behavior-preserving config typing, shared pure-`std` XDG and hook seams, unconditional launch config and input resolution, and explicit PTY/stream-matcher state machines to land before launch UX work.
- [Repository and module layout](Repository%20and%20module%20layout/README.md): behavior-preserving nested directory reorganization across `src/`, `plugins/`, `tests/fixtures/`, and `nix/`, plus replacing the Bash/Python/`jq` `tools/agentelegraph-mux-e2e` driver with a pure-Rust `src/bin/mux_e2e/` binary.
- [Uniform query and outbound status](Uniform%20query%20and%20outbound%20status/readme.md): uniform typed query interface across CLI, HTTP, MCP, and storage, five-tool MCP consolidation, and piggybacked live caller awareness on every command.
- [Unread timeout alerts](Unread%20timeout%20alerts/readme.md): delayed "not-read" notifications for pending peer messages, durable at-most-once alert scheduling, anti-loop safety invariants, rendering, and pull-based delivery status.
