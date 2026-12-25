---
state: implemented
needs:
  - http-middleware-and-cancel-auth
  - unified-credential-store-and-patcher
  - atomic-batch-and-wal-hardening
  - opencode-zero-echo-and-delivery
  - push-bridge-durability-and-alerts
  - session-epoch-and-activity-refresh
  - pre-reg-and-hook-hardening
  - pty-sigterm-and-cancel-flush
  - cli-send-reply-and-dry-run
  - mcp-proxy-reconnect-hardening
  - spoofing-privacy-and-pagination
  - stream-drop-and-channel-safety
observed-commit: d0c971c
---

# Security and reliability hardening

Eliminate every critical security, authentication, silent message-loss, deadlock, and cross-harness pre-registration defect blocking a hardened `v0.2.1` release while prefactoring shared HTTP, credential, hook-patching, and storage foundations along the way.

| Before | After |
| --- | --- |
| Unauthenticated `POST /waiters/cancel`, `text/plain` CSRF, stale `bound_session` ownership, and forged broker alerts allow session takeover and secret/body exfiltration | Authenticated cancel and monotonic `session_epoch` ownership, router-wide `Host`/`Origin`/JSON/`RequestBodyLimitLayer` middleware, reserved system alert identity, and metadata/note redaction fail closed |
| Non-loopback Tailscale `/mcp` requests return `403`, and dropped `/mcp` streams, `push-bridge` failures, OpenCode `never` rendering, and CLI `send --wait-reply` silently lose messages | Non-loopback `allowed_hosts` works on `/mcp`, body-drop middleware tears down dead streams, `push-bridge` and OpenCode deliver durably, and CLI `send` handles `--wait-reply` and `--dry-run` accurately |
| Default `hook_pre_register: true` locks Codex out for `ttl_seconds` and breaks Claude/Antigravity `on-demand`/`send-only` calls on `send`, `revoke`, `ack`, and `query` | One `std::fs::File::lock`-locked credential store and shared 6-tool `PreToolUse` patcher keep Codex, Claude Code, Antigravity, and `mcp-proxy` authenticated across all six tools |
| Resumed Antigravity PTY sessions deadlock on `SIGTERM`, alert/broadcast sweeps split across many transactions, and `since_id` pagination skips rows | PTY exit banners cancel cleanly after signals, alert and broadcast batches commit atomically in one transaction, and `since_id` seeks forward by `id ASC` |

**Scope:** Perf, reliability, and security hardening · Targets broker HTTP/MCP/SQLite core, `mcp-proxy`, `push-bridge`, PTY launcher, hooks, and OpenCode plugin · Constraint: `v0.2.1` release critical path with one SQLite migration (`0015`) and flat MCP catalog `<= 4,500 B`.

## Desired state

- **Fail-closed HTTP, MCP, and session security:** router-wide middleware enforces `Content-Type: application/json`, `Host`, fail-closed `Origin`, and `tower_http::limit::RequestBodyLimitLayer` limits (covering `/mcp`), populates `rmcp` `allowed_hosts` from `server.host` and `server.allowed_hosts`, authenticates `POST /waiters/cancel` (blocking unauthenticated takeover and `wake_command` triggers), binds `mcp_sessions` to a monotonic `session_epoch`, reserves `BROKER_SYSTEM_SESSION_ID` plus `agentelegraph.*` metadata keys, and redacts `ack_note`, `metadata`, and `idempotency_key` on `include_body: false` queries.
- **Zero silent message loss and atomic persistence:** dropped `POST /mcp` and `GET /mcp` streams cancel orphaned waiters and retire dead push channels, `DELETE /mcp` checks owner identity, `send`/`ack`/`revoke` refresh `last_seen_at`, `wait_reply_seconds` hands off late replies to push channels, `push-bridge` uses a durable outbox with `SIGTERM` handling, OpenCode handles `metadata_only` envelopes and `promptAsync` errors, `agentelegraph send` renders `--wait-reply` and `--dry-run` cleanly, alert sweeps (both `UnreadTimeout` and `AckExpiry`) and filtered broadcasts commit atomically in single transactions, and SQLite enforces `0o700`/`0o600` permissions on parent directories and WAL sidecars.
- **Cross-harness pre-registration and reconnect parity:** a unified `std::fs::File::lock`-locked `0o600` credential store (`src/hooks/state_store.rs`) and shared 6-tool `PreToolUse` patcher (`src/hooks/patch.rs`) serve Codex, Claude Code, Antigravity, CLI credentials, PTY cancel, and `mcp-proxy` without lockouts, cross-session secret leaks, or reconnect hot loops, while `AGENTELEGRAPH_DISABLE=1` and resumed PTY `SIGTERM` cancellation hold end to end.
- **Accurate forward pagination:** `QueryView::Messages` with `since_id` defaults to `QuerySort::IdAsc` (`ORDER BY m.id ASC`) with an `O(log N)` primary-key seek and rejects incompatible sort orders.

### Check

- `cargo test --workspace` passes security exploit regressions (`POST /waiters/cancel` auth, `Host`/`Origin`/`text/plain` CSRF, Tailscale non-loopback `Host` on `/mcp`, stale `session_epoch` rejection, alert/channel spoofing, `include_body: false` redaction, oversized `/mcp` bodies), atomic batch and WAL permission tests, `since_id` `EXPLAIN QUERY PLAN` tests, pre-registered `on-demand`/`send-only` E2E tests across all harnesses, `mcp-proxy` and `push_channels` disconnect/restart tests, `push-bridge` `fail_next`/`SIGTERM` tests, and PTY `SIGTERM` + `ExitBanner` tests.
- `bun test plugins/opencode/agentelegraph.test.ts` passes `metadata_only`/`never` delivery, disk persistence, secret isolation, race, and error-handling regressions.
- `nix flake check` passes all Rust, Clippy, schema-budget (`<= 4,500 B`), shell, module, and formatting checks.

## Scope boundaries

### Non-Goals

- **Ack-lease renewal, `Pending → Delivered` promotion on `ack`, `idx_messages_ack_lease_expiry`, `ack_expired_condition`, and `AlertSweepKind` deduplication:** already merged on `master` in PR `#219` (`migrations/0014_ack_expiry_alerts.sql`).
- **Per-identity `wake_command` implementation:** already merged on `master` in PR `#220` (`src/broker/wake.rs`); this plan accounts for its auth, dormant-seeding `session_epoch`, `BrokerWakeProbe` redaction, and `reply_waiters` liveness seams without duplicating wake execution logic, while Nix option exposure belongs to [Storage, CLI, packaging, and verification](../14%20Storage%20CLI%20packaging%20and%20verification/_0-overview.md).
- **Pure `BrokerState::query`, SQLite row-decoder consolidation, full CLI/MCP/display parity, Nix/setup packaging fixes, and integration-harness consolidation:** owned by [Storage, CLI, packaging, and verification](../14%20Storage%20CLI%20packaging%20and%20verification/_0-overview.md).
- **External stdio plugin runtime, multiplexer plugins, storage plugins, long-tail formal verification, and upstream-gated Antigravity native push delivery:** owned by plans [06](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [07](../07%20Multiplexer%20plugins/_0-overview.md), [08](../08%20Storage%20plugins/_0-overview.md), [09](../09%20Long-tail%20verification%20and%20formal%20methods/_0-overview.md), and [11](../11%20Programmatic%20and%20low-turn%20messaging/_0-overview.md).

### Rabbit Holes

> [!WARNING]
> Serialize every leaf touching `src/server/http.rs`, `src/storage/sqlite/`, `src/broker/send.rs`, or `src/channels/mod.rs` through explicit `needs:` edges so parallel waves never collide on hot files.
> Do not redact `metadata` on `include_body: false` without updating `BrokerWakeProbe::has_pending_messages` to filter synthetic alerts via reserved `BROKER_SYSTEM_SESSION_ID`.

- Do not rely on `axum::extract::DefaultBodyLimit` for `/mcp` body caps or on empty `rmcp` `allowed_origins` for browser CSRF defense; use `tower_http::limit::RequestBodyLimitLayer::new` and router-wide `Origin` middleware (see [`_1-decisions.md`](_1-decisions.md)).
- Do not add a second ad-hoc secret cache directory or per-harness `PreToolUse` patcher; build `src/hooks/state_store.rs` and `src/hooks/patch.rs` in Wave 1 and migrate every consumer onto them.
- Do not expand the MCP tool catalog schema beyond the flat Draft 2020-12 `<= 4,500 B` budget (`$defs`, `$ref`, `oneOf`, `anyOf` forbidden).

## Architecture and domains

Each threat and failure mode maps to a concrete fail-closed invariant and serialized wave boundary:

| Threat / failure class | Baseline failure | Hardened invariant |
| --- | --- | --- |
| Session takeover and CSRF (`P0-01`–`P0-04`) | Unauthenticated cancel, `text/plain` `POST`, stale `bound_session`, and Tailscale `/mcp` `403` | Router-wide `Host`/`Origin`/JSON/`RequestBodyLimitLayer` middleware, authenticated cancel, and monotonic `session_epoch` (`0015`) |
| Spoofing, leaks, and pagination (`P0-06`, `P0-07`, `P0-15`) | User metadata overwrites `from_session`, forged alerts, unredacted `ack_note`/`metadata`, and `since_id` skipping rows | Reserved system sender and metadata namespace, participant-gated redaction, and `QuerySort::IdAsc` PK seek |
| Silent message loss (`P0-05`, `P0-10`–`P0-14`) | Dead `/mcp` streams, `push-bridge` drain-then-fail, OpenCode `never`, CLI blank reply, PTY deadlock, and split alert/broadcast txns | Body-drop cancellation, durable outbox + `SIGTERM`, `metadata_only` handling, dry-run/reply fixes, PTY signal/banner decoupling, and single-tx batches |
| Harness pre-reg lockout (`P0-08`, `P0-09`, `P1-08`–`P1-09`, `P1-16`–`P1-20`) | Missing `codex/` lookup, 2-tool `PreToolUse`, unlocked cache RMW, and proxy reconnect spin | Unified `std::fs::File::lock` `state_store`, shared 6-tool `patch.rs`, vendor-ordered proxy injection, and bounded reconnect backoff |

```mermaid
flowchart LR
  w1Http["http-middleware-and-cancel-auth"]
  w1Cred["unified-credential-store-and-patcher"]
  w1Batch["atomic-batch-and-wal-hardening"]
  w1Oc["opencode-zero-echo-and-delivery"]
  w1Bridge["push-bridge-durability-and-alerts"]

  w2Epoch["session-epoch-and-activity-refresh"]
  w2Hooks["pre-reg-and-hook-hardening"]
  w2Pty["pty-sigterm-and-cancel-flush"]
  w2Send["cli-send-reply-and-dry-run"]
  w2Proxy["mcp-proxy-reconnect-hardening"]

  w3Spoof["spoofing-privacy-and-pagination"]
  w4Stream["stream-drop-and-channel-safety"]

  w1Http --> w2Epoch
  w1Batch --> w2Epoch
  w1Cred --> w2Hooks
  w1Http --> w2Pty
  w1Cred --> w2Pty
  w1Batch --> w2Send
  w1Http --> w2Proxy
  w1Cred --> w2Proxy
  w2Epoch --> w3Spoof
  w3Spoof --> w4Stream
  w2Proxy --> w4Stream
```

| Domain | Owns | Leaves |
| --- | --- | --- |
| `01 Security/` | Shared Axum security middleware, cancel auth, `session_epoch` (`0015`), alert/envelope spoofing, query redaction, and `since_id` pagination | [`01 HTTP middleware and cancel auth`](01%20Security/01%20HTTP%20middleware%20and%20cancel%20auth.md), [`02 Session epoch and activity refresh`](01%20Security/02%20Session%20epoch%20and%20activity%20refresh.md), [`03 Spoofing privacy and pagination`](01%20Security/03%20Spoofing%20privacy%20and%20pagination.md) |
| `02 Storage/` | Atomic single-transaction alert and broadcast batches plus DB directory and WAL sidecar permissions | [`01 Atomic batch and WAL hardening`](02%20Storage/01%20Atomic%20batch%20and%20WAL%20hardening.md) |
| `03 Harnesses/` | Unified `std::fs::File::lock`-locked credential store, shared 6-tool `PreToolUse` patcher, and Codex/Claude/Antigravity hook hardening | [`01 Unified credential store and patcher`](03%20Harnesses/01%20Unified%20credential%20store%20and%20patcher.md), [`02 Pre-reg and hook hardening`](03%20Harnesses/02%20Pre-reg%20and%20hook%20hardening.md) |
| `04 Clients/` | OpenCode delivery and parity, `push-bridge` durable outbox, PTY `SIGTERM` deadlock fix, and CLI `send` reply/dry-run fixes | [`01 OpenCode zero-echo and delivery`](04%20Clients/01%20OpenCode%20zero-echo%20and%20delivery.md), [`02 Push-bridge durability and alerts`](04%20Clients/02%20Push-bridge%20durability%20and%20alerts.md), [`03 PTY SIGTERM and cancel flush`](04%20Clients/03%20PTY%20SIGTERM%20and%20cancel%20flush.md), [`04 CLI send reply and dry-run`](04%20Clients/04%20CLI%20send%20reply%20and%20dry-run.md) |
| `05 Lifecycle/` | `mcp-proxy` reconnect/injection hardening, dropped `/mcp` stream cleanup, `DELETE /mcp` ownership, and `PushChannelRegistry` / `reply_waiters` races | [`01 MCP proxy reconnect hardening`](05%20Lifecycle/01%20MCP%20proxy%20reconnect%20hardening.md), [`02 Stream drop and channel safety`](05%20Lifecycle/02%20Stream%20drop%20and%20channel%20safety.md) |

- **Settled ADRs, reuse-ladder table, and compromises:** [`_1-decisions.md`](_1-decisions.md)
