# Session binding and local hardening plan

This plan hardens `agentelegraph` on loopback (`127.0.0.1`) so connected MCP sessions cannot spoof another peer's `from_session` or drain another peer's inbox, and restricts SQLite database files to the owning user.

## Domain grouping

- **Core and storage:** Per-session capability secrets, typed authorization errors, additive SQLite migration, and owner-only Unix file/directory permissions (`u=rwx,go=` / `u=rw,go=`).
- **MCP enforcement:** Binding each Streamable HTTP `BrokerMcpHandler` (`Mcp-Session-Id`) to its registered `SessionId`, enforcing ownership on `send_message` and `wait_for_message`, and allowing reconnect re-binding via `session_secret`.
- **Verification:** Unit, E2E, and live-agent test coverage for anti-spoofing, reconnect re-binding, and Unix DB file modes, plus `README.md` documentation.
