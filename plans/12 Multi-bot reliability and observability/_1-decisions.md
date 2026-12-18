# Architectural decisions

Rationale and Alternatives Considered for [Multi-bot reliability and observability](_0-overview.md).

## 1. Cross-machine security and supported topologies: Tailscale and raw WireGuard vs. broker TLS or `server.auth_token`

**Decision:** Keep `agentelegraph` free of custom TLS, mTLS, application-layer bearer tokens, and multi-broker federation.
Support two explicit network-layer topologies and write `docs/networking.md` as a concise, high-level wiring guide (not a step-by-step tutorial) linking out by exact page title to official [Grants](https://tailscale.com/docs/features/access-control/grants), [Grant examples](https://tailscale.com/docs/reference/examples/grants), [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve), [tailscale serve command](https://tailscale.com/docs/reference/tailscale-cli/serve), [Quick Start](https://www.wireguard.com/quickstart/), and [Cryptokey Routing](https://www.wireguard.com/#cryptokey-routing) documentation so the official docs carry Tailscale and WireGuard syntax details:

| Topology | Broker bind | Exposure and access control | Trade-off |
| --- | --- | --- | --- |
| Loopback-only + tunnel/proxy (recommended) | `server.host: "127.0.0.1"`, `server.port: 7337` | Expose with `tailscale serve --bg --tcp 7337 tcp://127.0.0.1:7337` (or SSH `-L`) and scope access via [Grants](https://tailscale.com/docs/features/access-control/grants). | Avoids boot-order races when VPN interfaces come up after `launchd`/`systemd` and keeps `agentelegraph` off network interfaces. |
| Direct VPN interface bind | `server.host` set to Tailscale (`100.x.y.z`) or raw WireGuard (`10.x.y.z`) IP | Enforce host-to-host access via [Grants](https://tailscale.com/docs/features/access-control/grants) or [Cryptokey Routing](https://www.wireguard.com/#cryptokey-routing) (`AllowedIPs`). | Zero local proxy hop, but requires the VPN interface address to exist before `agentelegraph serve` binds. |

**Alternatives considered:**

- **Broker-managed TLS + mTLS or `server.auth_token`:** Adds certificate lifecycle or extra bearer-secret plumbing across `serve`, `mcp-proxy`, hooks, and every CLI subcommand even though Tailscale Grants and WireGuard `AllowedIPs` already authenticate host-to-host tunnels cryptographically.
- **Multi-broker federation / replication:** Introduces split-brain, vector-clock, and cross-node SQLite sync complexity that is unnecessary when multiple hosts on the same tailnet or WireGuard mesh can address one shared broker while preserving identical `session_id` routing.

## 2. Static bot credentials: `secret_env` / `secret_file` vs. inline YAML secrets

**Decision:** Resolve permanent identity secrets in `sessions.identities.<name>` exclusively through `secret_env` (environment variable name) or `secret_file` (path to a `0o600` file, trimmed), matching `shell-hygiene` and SecretSpec workflows.

**Alternatives considered:**

- **Inline `secret:` string in `config.yaml`:** Encourages committing or echoing plaintext credentials in user config files and leaks secrets in `agentelegraph config show`.
- **Unauthenticated `allow_takeover: true` without a secret:** Lets any local process or peer spoof `"hank"` and hijack his unread inbox and outbound identity.

## 3. Explicit acknowledgment and lifecycle states vs. modifying `wait_for_message` drain semantics

**Decision:** Preserve `pending` -> `delivered` | `revoked` on `wait_for_message` by default (`require_ack: false`), and add an orthogonal recipient progress layer (`unacked` -> `accepted` -> `started` -> `finished` | `failed`) plus opt-in `require_ack: true` with `ack_timeout_seconds` visibility leases.

**Alternatives considered:**

- **Breaking `wait_for_message` so every session must explicitly `ack` every message:** Adds an extra LLM tool turn to every casual interactive chat exchange where auto-drain is already ideal.
- **Piggybacking status updates onto `wait_for_message` parameters only:** Forces a bot (such as Agnes) to wait until the end of a turn to report `accepted` or `started`, defeating mid-task crash visibility.

## 4. MCP tool surface vs. 20k-token customization budget and Plan `04` alignment

**Decision:** Keep `idempotency_key`, `require_ack`, and `ack_timeout_seconds` as compact optional fields on `send_message`, expose `include_recent_messages` on `register`, add one compact `ack_message` tool (`message_id`, `status`, optional `note`, optional `session_id`/`session_secret`, bringing the pre-Plan-`04` catalog to six tools while staying at `<= 4,500 B`), and serve history and activity reads via HTTP (`GET /messages`, `GET /activity`) and CLI (`agentelegraph messages`, `agentelegraph activity`).
[Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) is pre-reconciled to preserve `ack` as the compact sixth tool (`register`, `query`, `send`, `revoke`, `wait`, `ack`) within the `<= 4,500 B` cap.

**Alternatives considered:**

- **Adding three separate MCP tools (`list_messages`, `ack_message`, `get_activity`):** Pushes the MCP tool catalog past the flat Draft 2020-12 byte budget and duplicates read-only query surfaces that [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md) consolidates into `query`.
- **CLI-only `agentelegraph ack` with zero MCP ack tool:** Forces sandboxed or desktop MCP clients (such as Claude Desktop or Codex without shell approval) to ask for command approval just to acknowledge a message.

## 5. Idempotency conflict behavior: `409 Conflict` on mismatched payload vs. silent return

**Decision:** When `(from_session, idempotency_key)` already exists, return the original message with `deduplicated: true` when `(to_session, body, normalized thread_id)` match, and return `409 Conflict` (`DomainError::IdempotencyConflict`) when the caller reuses an existing key with a different recipient, body, or thread.

**Alternatives considered:**

- **Silently returning the original message even on payload mismatch:** Hides genuine sender bugs where a bot accidentally reuses a static key across unrelated requests.
- **Overwriting the original message row:** Mutates an already-queued or delivered audit record and breaks FIFO immutability.

## 6. HTTP auth headers for `GET /messages` and metadata-only `GET /activity`

**Decision:** Authenticate `GET /messages` and `GET /messages/{id}` via `X-Agentelegraph-Session-Id` and `X-Agentelegraph-Session-Secret` HTTP headers rather than URL query parameters, and keep `GET /activity` strictly metadata-only (omitting message bodies, matching `GET /sessions` and `GET /healthz`).

**Alternatives considered:**

- **Passing `session_secret` in URL query parameters (`?session_secret=...`):** Leaks credentials into HTTP proxy logs, terminal scrollback, and shell histories.
- **Returning message body previews in `GET /activity`:** Breaks session-level message privacy on an unauthenticated operator overview endpoint.

## 7. Additive-only messaging grants and identity roles vs. mixed allow/deny rules

**Decision:** Model `policy` after Tailscale Grants (*RBAC like it was meant to be*) using strictly additive, order-independent `policy.grants` (`from`, `to`, optional `broadcast: bool`) paired with `roles` on `sessions.identities.<id>` (`role:<name>` selectors alongside session IDs and `*`/`?` globs), staying open when `policy.grants` is empty and `policy.enforce` is `false` and switching to strict default-deny whenever `policy.grants` is non-empty or `policy.enforce` is `true`.

**Alternatives considered:**

- **Mixed `allow_to` / `deny_to` rules with `default_allow` and `allow_broadcast_by_default` toggles:** Introduces shadow-rule hazards, multi-rule precedence conflicts, and config bloat where operators must mentally trace interacting allow and deny rules across overlapping globs.
- **Session-name globs only without identity `roles`:** Forces naming conventions to encode authorization boundaries and requires editing every policy rule whenever a bot joins or leaves a functional group.
