---
state: proposed
needs:
  - broker-prefactoring
  - idempotency-keys
  - permanent-bot-identities
  - conversation-history-retrieval
  - explicit-ack-and-message-status
  - ack-lease-expiry-and-crash-visibility
  - messaging-acls-and-broadcast-policy
  - activity-and-wait-time-view
  - networking-and-operator-guides
observed-commit: 9c9f6b6
---

# Multi-bot reliability and observability

## Observed state

Running always-on multi-bot fleets across coding harnesses exposes five operational gaps in `agentelegraph`:

- **No sender idempotency on `send_message`:** `agentelegraph mcp-proxy` avoids blind retries on mid-flight disconnects (`ToolRetryPolicy::PreSendOnly` in `src/proxy/state.rs`), so a manual retry from a sender inserts a duplicate message row with a fresh `message_id` because `messages` carries no `idempotency_key` uniqueness constraint.
- **Ephemeral per-harness identities and no thread history fetch:** `sessions` updates `vendor` in place on `ON CONFLICT(session_id)`, but `session_secret` values are dynamically generated and cached per harness rather than statically configured, forcing TTL waits when switching a bot between Claude Code and Codex without a clean exit, and previously `delivered` messages cannot be fetched back to resume mid-thread context.
- **Drain-on-read delivery with no explicit acknowledgment:** `DeliveryState` models only `pending`, `delivered`, and `revoked` (`src/core/model/delivery.rs`), so `wait_for_message` marks requests `delivered` immediately on fetch; if a recipient crashes before acting, the sender has no crash visibility or `accepted` / `started` / `finished` / `failed` progress states.
- **No peer-to-peer ACLs or broadcast gating:** `BrokerService::send_message` (`src/broker/send.rs`) prevents sender spoofing and enforces `min_recipients` / `max_recipients` count guards on `to_filter`, but lacks policy rules governing which sessions may message specific peers or initiate team-wide broadcasts.
- **Session-only inspection and undocumented multi-machine networking:** `agentelegraph status` and `agentelegraph sessions` report aggregate counts and per-session `unread_count`, without showing active peer pairs, requests waiting for acknowledgment or reply, or wait age, and `docs/` does not explain how to link two machines over Tailscale or raw WireGuard.

## Non-goals

- Implementing custom TLS, mTLS, application-layer `server.auth_token` bearer authentication, or multi-broker federation is out of scope; cross-machine setups rely on Tailscale Grants or raw WireGuard cryptokey routing (`AllowedIPs`) as documented in `docs/networking.md`.
- Building a full job scheduler, work-ownership engine, or approval workflow is out of scope; message status states (`accepted`, `started`, `finished`, `failed`) track communication and handoff progress while job ownership remains in external trackers.
- Replacing `list_sessions`, `GET /sessions`, and `agentelegraph sessions` with the consolidated `query` surface belongs to [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md); this plan reserves SQLite migrations `0007`–`0010` directly after `0006_session_exited_at.sql` (ahead of Plan `04`'s `0011`, Plan `05`'s `0012`, and Plan `10`'s `0013`), adds `ack_message` as a sixth compact MCP tool within the `<= 4,500 B` catalog cap, and exposes read-only `GET /messages`, `GET /activity`, `agentelegraph messages`, and `agentelegraph activity` aligned cleanly with Plan `04`'s consolidated `POST /query` and six-tool catalog.
- Delayed asynchronous unread-timeout push notifications belong to [Unread timeout alerts](../05%20Unread%20timeout%20alerts/_0-overview.md); ack-lease configuration shares the top-level `messages:` config namespace so Plan `05`'s `messages.default_unread_alert_after_seconds` composes cleanly without section collisions.
- External storage plugin process supervision belongs to [Storage plugins](../08%20Storage%20plugins/_0-overview.md); every storage change maintains full `InMemoryStore` and `SqliteStore` parity behind `BrokerStore` and the shared contract test runner.

## Rabbit holes

> [!WARNING]
> Keep the serialized flat Draft 2020-12 MCP tool catalog within the `<= 4,500 B` budget (zero `$defs`, `$ref`, `oneOf`, or `anyOf`) so Antigravity CLI's 20k-token customization ceiling never evicts `agentelegraph` tools.

- Do not store raw bot secrets in plaintext `config.yaml` or pass `session_secret` in HTTP URL query strings; permanent identities resolve secrets exclusively via `secret_env` or `secret_file`, and authenticated `GET` endpoints pass credentials via `X-Agentelegraph-Session-Id` / `X-Agentelegraph-Session-Secret` headers (following `shell-hygiene`).
- Do not break zero-config interactive sessions: default `require_ack` stays `false` (preserving auto-drain on `wait_for_message`), default `policy.enforce` stays `false` with an empty `policy.grants` list (keeping unconfigured sessions open), and dynamic ad-hoc sessions behave identically when `sessions.identities` is empty.
- Do not allow `GET /messages`, `GET /messages/{id}`, or `register.include_recent_messages` to expose third-party messages; every history or single-message read enforces caller authentication and scopes strictly to `from_session == caller OR to_session == caller`, while `GET /activity` stays strictly metadata-only (zero message bodies).
- Do not let an unacknowledged-lease re-queue silently loop forever; track `delivery_attempts` and surface explicit `ack_expired: true` when lease expiry is reached, capping opt-in redelivery at `messages.max_delivery_attempts`.

## Architecture and domain split

Design rationale and Alternatives Considered live in [Architectural decisions](_1-decisions.md).
The plan starts with a small prefactoring seam and then splits into six orthogonal domains delivered as incremental, independently shippable PRs with strictly ordered SQLite migrations (`0007` -> `0008` -> `0009` -> `0010`):

- **Prefactoring:** injectable `Clock` (`SystemClock` / `ManualClock`), `BrokerOptions` wired through `BrokerService`, `serve`, and `TestServer`, and a shared generic `InMemoryStore`/`SqliteStore` contract test runner in `src/storage/contract_tests.rs`.
- **Idempotency (`0007`):** sender-provided `idempotency_key` on single-recipient `send_message` / `POST /messages/send` / `agentelegraph send` backed by a SQLite partial unique index and `InMemoryStore` parity, returning the original `message.id` with `deduplicated: true` on matching retries, `409 Conflict` on payload mismatch, and safe mid-flight retries in `agentelegraph mcp-proxy`.
- **Identities (`0008`):** declarative `sessions.identities` in `config/defaults.yaml` with `secret_env` / `secret_file` credentials and immediate cross-vendor takeover on `register`, paired with authenticated read-only conversation history (`GET /messages`, `agentelegraph messages`, and optional `register.include_recent_messages`) backed by composite message indexes.
- **Acknowledgments (`0009`–`0010`):** lightweight recipient lifecycle states (`accepted`, `started`, `finished`, `failed`) with optional `ack_note`, compact `ack_message` MCP tool + `POST /messages/{id}/status` + `GET /messages/{id}` + `agentelegraph ack` / `agentelegraph status --message`, plus opt-in `require_ack` / `ack_timeout_seconds` lease expiry and bounded redelivery.
- **Policy:** declarative additive-only `policy.grants` table in `config/defaults.yaml` (`policy.enforce`, `policy.grants` connecting `from` and `to` `role:<name>` or session-glob selectors with optional `broadcast: true`) paired with `roles` on `sessions.identities`, evaluated purely and order-independently in `src/core/policy.rs` ahead of storage writes.
- **Observability:** read-only metadata-only `BrokerStore::activity_snapshot`, `GET /activity`, and `agentelegraph activity` rendering active peer conversations, requests awaiting acknowledgment or reply, and deterministic elapsed wait durations.
- **Docs:** concise, high-level `docs/networking.md` (not a step-by-step tutorial) seeding the `agentelegraph` wiring for loopback-only + tunnel/proxy (`tailscale serve` / SSH `-L`) and direct VPN bind topologies while linking official Tailscale and WireGuard docs by exact page title, `docs/multi-bot-workflows.md` recipes, updated `README.md`, `docs/cli-and-mcp.md`, and `skills/agentelegraph/SKILL.md`, plus config-validation tests over the documented YAML snippets.

```mermaid
flowchart LR
  pre["prefactoring: broker-prefactoring"]
  idem["idempotency: idempotency-keys (0007)"]
  idStatic["identities: permanent-bot-identities"]
  idHist["identities: conversation-history-retrieval (0008)"]
  ackCore["acknowledgments: explicit-ack-and-message-status (0009)"]
  ackLease["acknowledgments: ack-lease-expiry-and-crash-visibility (0010)"]
  acl["policy: messaging-acls-and-broadcast-policy"]
  obs["observability: activity-and-wait-time-view"]
  docs["docs: networking-and-operator-guides"]

  pre --> idem
  pre --> idStatic
  idStatic --> acl
  idem --> idHist
  idStatic --> idHist
  idHist --> ackCore
  ackCore --> ackLease
  idHist --> obs
  ackLease --> obs
  idem --> docs
  idStatic --> docs
  idHist --> docs
  ackLease --> docs
  acl --> docs
  obs --> docs
```

## Desired state

- `BrokerService` accepts an injectable `Clock` and `BrokerOptions` (wired through `serve` and `TestServer`), and `src/storage/contract_tests.rs` verifies behavioral parity between `InMemoryStore` and `SqliteStore` across every `BrokerStore` operation.
- Single-recipient `send_message`, `POST /messages/send`, and `agentelegraph send` accept an optional `idempotency_key` that deduplicates matching retries to the original message (`deduplicated: true`, single SQLite row, zero duplicate wakeups), rejects conflicting payloads with `409 Conflict`, rejects `to_filter` combinations with `400 Bad Request`, and enables safe mid-flight retries in `agentelegraph mcp-proxy`.
- `sessions.identities` declares permanent bot identities backed by `secret_env` or `secret_file` credentials so a bot switching harnesses immediately takes over its `session_id` (updating `vendor`, cancelling stale waiters and push subscribers, rejecting unauthorized takeovers even past TTL expiry, and retaining pending and historical messages) and pulls recent conversation history via `GET /messages`, `agentelegraph messages`, or `register.include_recent_messages`.
- Messages support explicit recipient acknowledgment and progress transitions (`accepted`, `started`, `finished`, `failed`) via `ack_message`, `POST /messages/{id}/status`, and `agentelegraph ack`, sender and recipient inspection via `GET /messages/{id}` and `agentelegraph status --message`, and opt-in `require_ack` / `ack_timeout_seconds` lease expiry that surfaces `ack_expired: true` on recipient crashes and bounds opt-in redelivery at `messages.max_delivery_attempts`.
- Declarative additive `policy.grants` and `sessions.identities.<id>.roles` in `config/defaults.yaml` enforce default-deny peer grants and `to_filter` broadcast permissions before any storage write (returning `403 Forbidden` on `DomainError::PolicyDenied` atomically with zero rows written), while keeping unconfigured sessions open when `policy.grants` is empty and `policy.enforce` is `false`.
- `agentelegraph activity` and metadata-only `GET /activity` display active peer conversations, waiting or `ack_expired` requests, recipient liveness, and elapsed wait durations in both JSON and aligned human tables.
- `docs/networking.md`, `docs/multi-bot-workflows.md`, `README.md`, `docs/cli-and-mcp.md`, and `skills/agentelegraph/SKILL.md` document the two cross-machine topologies (linking out to official Tailscale and WireGuard docs) and every multi-bot workflow, with automated tests verifying that documented YAML config snippets pass `agentelegraph config check`.
- End-to-end integration tests under `tests/e2e_broker/` (plus `tests/mcp_proxy.rs` and `tests/config_cli.rs`) exercise all five multi-bot workflows over real HTTP + MCP + WAL SQLite.
- The flat Draft 2020-12 MCP tool catalog stays at or below `4,500` serialized bytes with zero `$defs`, `$ref`, `oneOf`, or `anyOf`, and `nix/harness-permissions.nix` covers `messages`, `ack`, and `activity`.

### Check

- `cargo test` passes unit tests, the shared `InMemoryStore`/`SqliteStore` contract suite (`src/storage/contract_tests.rs`), SQLite migration tests (`0007`–`0010`), MCP flat Draft 2020-12 schema-budget tests (`<= 4,500 B`), `tests/mcp_proxy.rs` idempotent-retry tests, `tests/config_cli.rs` doc-snippet validation tests, and all five end-to-end multi-bot workflows under `tests/e2e_broker/`:
  - **Idempotency workflow:** retry deduplication (`deduplicated: true`, single SQLite row, zero duplicate wakeup), conflicting payload `409 Conflict`, and `to_filter` + `idempotency_key` `400 Bad Request`.
  - **Permanent identity and vendor-switch workflow:** `"hank"` switching from `claude-code` to `codex` with `secret_env`/`secret_file` (zero TTL wait, superseded Claude waiter cleanly cancelled, pending messages inherited, prior delivered history fetched via `GET /messages` / `agentelegraph messages` / `register.include_recent_messages`, unauthorized takeover rejected even past TTL expiry).
  - **Explicit ack and crash-visibility workflow:** `"agnes"` walking `accepted` -> `started` -> `finished` (and `failed` with `ack_note`) while `"hank"` inspects `GET /messages/{id}` / `agentelegraph status --message`, plus crash simulation proving `ack_expired: true` after `ack_timeout_seconds` and bounded opt-in redelivery up to `max_delivery_attempts`.
  - **ACL and broadcast policy workflow:** zero-config open mode, explicit `enforce: true` deny-all lock-down, role-to-role / role-to-glob / session-to-role additive grants, `403 PolicyDenied` on ungranted direct sends, and atomic zero-row rejection on unauthorized `to_filter` broadcasts.
  - **Activity and wait-time workflow:** multi-pair mix of replied threads, pending messages, and `ack_expired` requests verified via `GET /activity` and `agentelegraph activity` (JSON and aligned human output) with deterministic elapsed wait durations.
- `agentelegraph config check`, `agentelegraph config print-default`, and `agentelegraph config schema` validate all `sessions.identities`, `messages`, and `policy` configuration additions with strict schema parity.
- `nix fmt` produces no diffs and `nix flake check` passes all Rust, Clippy, shell, module, plugin, and `nix/harness-permissions.nix` checks.
- **Closing lifecycle:** once all nine leaves are implemented, remove this plan directory, promote any remaining durable architectural rationale to `docs/`, and run a quick `plans check --stale` pass across remaining open plans (`02`–`11`) to confirm zero drift.
