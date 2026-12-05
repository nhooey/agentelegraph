---
state: implemented
needs: [connection-session-binding]
touches: [tests/, README.md]
observed-commit: faee68a
---

# Spoofing and permission tests

## Observed state

`tests/e2e_broker.rs` verifies happy-path delivery across two clients and broker restart, but does not test cross-session `from_session` spoofing, unauthorized inbox draining, reconnect re-binding via `session_secret`, or SQLite file permissions.

## Desired state

- `tests/e2e_broker.rs` verifies that a registered session cannot spoof another session's `from_session` on `send_message` and cannot drain another session's messages via `wait_for_message`.
- `tests/e2e_broker.rs` verifies that a bound connection can omit `from_session` / `session_id` and that a secondary or reconnected HTTP connection can re-bind using `session_secret` (including across a broker restart).
- A Unix test verifies the created SQLite database file mode is `0o600` (`u=rw,go=`).
- `README.md` documents connection session binding, `session_secret` for reconnects, and owner-only SQLite permissions.
- `nix fmt` and `nix flake check` pass cleanly.

## Transition

- Add anti-spoofing, reconnect-with-secret, and file-permission assertions to `tests/e2e_broker.rs`.
- Update `README.md` tool descriptions for `register`, `send_message`, and `wait_for_message`.
- Stage tracked files and verify `nix fmt` and `nix flake check` succeed.
