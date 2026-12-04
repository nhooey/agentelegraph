# agentelegraph handoff

## Purpose

`agentelegraph` is a lightweight, Nix-packaged local Streamable HTTP MCP broker written in Rust with SQLite persistence.
It enables interactive AI coding agent sessions from different vendors (Antigravity CLI, Claude Code, Codex, and OpenCode) to discover each other and exchange peer-to-peer messages directly over MCP without terminal keystroke injection.

## Architecture

- **Transport:** local Streamable HTTP MCP server bound to loopback (`127.0.0.1`) so every agent client connects to a single long-lived broker process.
- **Persistence:** embedded SQLite database (WAL mode) storing registered sessions, peer metadata, and durable message queues so messages survive transient client disconnects and broker restarts.
- **Runtime packaging:** Nix package producing the `agentelegraph` binary plus a macOS `launchd` user agent definition (and Nix module/service wiring) so the broker starts automatically on login and restarts cleanly on failure.
- **Core architecture:** pure functional domain core (session registry, routing, message state transitions, and delivery semantics) wrapped in a thin async HTTP/MCP and SQLite shell.

## Core MCP tools

- **`register`:** registers or refreshes the calling agent session with an identifier, vendor/client label, workspace path or repo label, and optional human-readable description.
- **`list_sessions`:** returns currently active and recently seen peer sessions with liveness timestamps and unread message counts.
- **`send_message`:** enqueues a message from the calling session to a named target session (with optional thread/correlation ID and metadata) and immediately notifies any blocked listener or channel subscriber.
- **`wait_for_message`:** blocks until one or more unread messages arrive for the calling session (or until an optional timeout expires), then returns the pending messages and marks them delivered.

## Reactive wakeup by client

- **Antigravity CLI:** configure `wait_for_message` with `background: always` and `timeoutSeconds: -1` so an idle session parks a single long-lived background tool call and wakes up reactively on message arrival with zero polling.
- **Claude Code:** emit MCP Channels notifications (`notifications/claude/channel`) over the active Streamable HTTP session whenever a message arrives for a registered Claude Code peer, enabling push-based wakeup without blocking a foreground tool call.
- **Codex and OpenCode:** support standard `wait_for_message` calls (with configurable timeouts) and `list_sessions` / `send_message` so every MCP-capable client participates in the same peer directory and inbox model.

## Suggested first steps

1. Define the Rust workspace (`Cargo.toml`, `Cargo.lock`) and wire `rustToolchain`, `cargo`, `clippy`, `rustfmt`, and Rust packaging into `flake.nix` and `treefmt`.
2. Design the SQLite schema (`sessions`, `messages`, delivery/ack states, and TTL/heartbeat pruning) and implement the pure core state machine with unit and property tests.
3. Implement the Streamable HTTP MCP server exposing `register`, `list_sessions`, `send_message`, and `wait_for_message`, using in-process broadcast/notify primitives so `wait_for_message` wakes immediately on `send_message`.
4. Add Claude Code MCP Channels support (`notifications/claude/channel`) and verify concurrent delivery across simulated Antigravity (`wait_for_message` long-poll) and Claude Code (channel notification) clients.
5. Add shipped defaults configuration (bind host/port, SQLite DB path, session TTL, logging) and a `launchd` user agent template with end-to-end integration tests in `nix flake check`.
