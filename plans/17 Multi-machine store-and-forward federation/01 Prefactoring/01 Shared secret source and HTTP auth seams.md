---
state: implemented
touches:
  - src/config/model.rs
  - src/config/validate.rs
  - src/broker/identities.rs
  - src/server/http.rs
  - src/cli/daemon/serve.rs
observed-commit: 25a09db
---

# Shared secret source and HTTP auth seams

## Observed state

Environment-variable and secret-file validation and loading are duplicated across `validate_server_security_config` / `validate_static_identities` (`src/config/validate.rs`), `resolve_entry_secret` (`src/broker/identities.rs`), and `resolve_admin_token_with` (`src/server/http.rs`).
In addition, `serve_with_unread_alert_sweeper` (`src/server/http.rs`) hardcodes a single background task instead of supervising multiple `CancellationToken`-scoped daemon workers, and `RESERVED_MCP_PATH_PREFIXES` omits `"federation"`.

## Desired state

- A shared `SecretSource` helper validates mutually exclusive `*_env` / `*_file` sources (rejecting inline values, blank names, `=` in env vars, and NUL bytes) and resolves them into redacted `SessionSecret` values via injectable environment and file readers with `~/` expansion.
- `server.admin_token_env` / `admin_token_file` and `sessions.identities.<id>.secret_env` / `secret_file` both delegate to the shared `SecretSource` validator and resolver with zero behavioral or YAML schema regressions.
- `RESERVED_MCP_PATH_PREFIXES` in `src/config/validate.rs` reserves `"federation"` alongside `"healthz"`, `"query"`, `"sessions"`, `"messages"`, and `"waiters"` so user `server.mcp_path` settings never shadow future federation endpoints.
- `src/server/http.rs` exposes a generic `serve_with_background_tasks` supervisor accepting an ordered list of `CancellationToken`-driven tasks (wrapping `serve_with_unread_alert_sweeper` cleanly) so shutdown cancels and awaits every daemon task deterministically.

### Check

- Existing unit and integration tests for `config`, `identities`, `admin_token`, and HTTP graceful shutdown pass unchanged, plus focused unit tests cover `SecretSource` error variants, `server.mcp_path: "/federation"` rejection, and multi-task cancellation ordering.
- `cargo test` and `cargo clippy --all-targets` pass cleanly.

## Transition

1. Factor shared `SecretSource` validation and injectable `resolve_secret_with` helpers out of `src/config/validate.rs`, `src/broker/identities.rs`, and `src/server/http.rs` while preserving existing YAML field names and error diagnostics.
2. Add `"federation"` to `RESERVED_MCP_PATH_PREFIXES` in `src/config/validate.rs` and cover it in `src/config/tests/validation.rs`.
3. Generalize `serve_with_unread_alert_sweeper` in `src/server/http.rs` over a small `serve_with_background_tasks` helper wired from `src/cli/daemon/serve.rs`, verifying clean cancellation and join on shutdown.
