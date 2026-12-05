# MCP broker plan

This plan covers building `agentelegraph`, a local Streamable HTTP MCP broker in Rust with SQLite persistence and Nix/launchd packaging.

## Domain grouping

- **Toolchain:** Rust crate layout, compiler lints, formatting, and `crane`-based Nix packaging.
- **Core:** Pure functional domain state machine (session registry, routing, delivery semantics) and WAL-mode SQLite persistence.
- **MCP server:** Loopback Streamable HTTP transport (`rmcp`), core peer-messaging MCP tools, and Claude Code MCP Channels push notifications.
- **Operations:** Shipped TOML defaults and sparse user config layering, macOS `launchd` Nix modules (`home-manager` and `nix-darwin`) plus standalone plist template, and end-to-end verification in `nix flake check`.

## Scope decisions

- **Packaging:** `crane` builds the Rust package, clippy checks, and tests inside `nix flake check`.
- **MCP transport:** Official `rmcp` crate over loopback (`127.0.0.1`), falling back to a thin `axum` JSON-RPC/SSE layer only if `rmcp` blocks custom `notifications/claude/channel` emission.
- **Access model:** Unauthenticated `127.0.0.1` loopback with caller-supplied or auto-generated session identifiers.
- **Configuration:** Complete shipped TOML defaults merged with sparse user overrides, environment variables, and CLI flags.
- **Service modules:** Flake exposes both `home-manager` and `nix-darwin` modules alongside a standalone `launchd` plist template.
