---
state: implemented
needs: [claude-code-channels, launchd-nix-modules]
touches: [tests/, flake.nix]
observed-commit: 8922160
---

# End to end checks

## Observed state

No end-to-end integration test suite or client configuration documentation exists in the repository.

## Desired state

- `tests/` runs an end-to-end loopback broker test against a temporary SQLite database verifying: session registration and discovery (`register`, `list_sessions`), Antigravity-style long-poll `wait_for_message` wakeup on `send_message`, Claude Code `notifications/claude/channel` push delivery, Codex/OpenCode bounded-timeout polling, and message durability across a broker restart.
- `agentelegraph config show` and `/healthz` are verified against the compiled binary.
- `nix flake check` runs formatting (`nixfmt`, `rustfmt`), `crane` clippy, unit and property tests, end-to-end integration tests, and Nix module evaluations.
- Documentation covers client setup snippets for Antigravity CLI (`background: always`, `timeoutSeconds: -1`), Claude Code (MCP Channels), Codex, and OpenCode.

## Transition

- Add end-to-end integration tests in `tests/e2e_broker.rs` exercising all client wakeup modes and restart persistence.
- Wire the integration test suite into `flake.nix` checks via `crane`.
- Document client setup and `launchd` usage in `README.md`.
- Stage all tracked files and verify `nix fmt` and `nix flake check` pass cleanly.
