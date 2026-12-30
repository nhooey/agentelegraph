# Multi-bot workflows

Task-oriented recipes for running always-on multi-bot fleets with permanent identities, idempotent retries, explicit acknowledgments, crash-visible leases, additive messaging grants, and live activity monitoring.
Zero-config interactive sessions continue to work without any of these settings (`require_ack: false`, `sessions.identities: {}`, `policy.enforce: false`, `policy.grants: []`).

## Permanent identities, vendor switches, and history retrieval

Declare permanent bot identities under `sessions.identities.<session_id>` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml` (or `/etc/agentelegraph/config.yaml`).
Each identity must specify exactly one of `secret_env` or `secret_file` (inline plaintext secrets are rejected during config validation), with optional `description`, `allow_takeover` (default `true`), and `roles`:

```yaml
sessions:
  identities:
    hank:
      secret_env: HANK_SESSION_SECRET
      description: "Release coordinator"
      allow_takeover: true
      roles: [coordinator]
    agnes:
      secret_file: "~/.config/agentelegraph/secrets/agnes.secret"
      description: "Build and deploy worker"
      allow_takeover: true
      roles: [worker, reviewer]
```

`agentelegraph serve` resolves `secret_env` and `secret_file` (expanding leading `~/` and trimming whitespace) at startup and fails fast if a configured secret source is missing or invalid.
Unauthorized callers cannot claim a permanent `session_id` even after `sessions.ttl_seconds` expires.

### Switching a bot across vendors

When `hank` switches from `claude-code` to `codex`, call `register` with the same `session_id` and pre-provisioned `session_secret`, and pass `include_recent_messages` (capped at `50`) to hydrate recent thread context in the same call:

```json
{
  "session_id": "hank",
  "vendor": "codex",
  "workspace": "/repo/app",
  "mode": "listen",
  "session_secret": "<value of HANK_SESSION_SECRET>",
  "include_recent_messages": 20
}
```

With `allow_takeover: true`, the broker immediately updates `vendor` in place, cancels the superseded harness's parked `wait` listener or Claude channel subscriber, keeps pending and delivered messages intact, and returns `recent_messages` scoped to `hank`.

## Waking idle headless bots with `wake_command`

Configure an operator-owned `wake_command` under `sessions.identities.<session_id>` so the broker can spawn a one-shot headless bot across any of the five supported harnesses (`codex`, `claude-code`, `opencode`, `antigravity`, `grok`) whenever a peer message arrives and the identity has no active `wait` listener or push channel subscriber.

```yaml
sessions:
  identities:
    codex-worker:
      secret_env: CODEX_WORKER_SECRET
      description: "Headless Codex worker"
      wake_command: ["codex", "exec", "Drain pending agentelegraph messages for codex-worker and reply."]
      wake_cooldown_seconds: 30
      wake_timeout_seconds: 300
      wake_working_dir: "/srv/repos/app"
    claude-worker:
      secret_env: CLAUDE_WORKER_SECRET
      description: "Headless Claude Code worker"
      wake_command: ["claude", "-p", "Drain pending agentelegraph messages for claude-worker and reply."]
      wake_cooldown_seconds: 30
      wake_timeout_seconds: 300
      wake_working_dir: "/srv/repos/app"
    opencode-worker:
      secret_env: OPENCODE_WORKER_SECRET
      description: "Headless OpenCode worker"
      wake_command: ["opencode", "run", "Drain pending agentelegraph messages for opencode-worker and reply."]
      wake_cooldown_seconds: 30
      wake_timeout_seconds: 300
      wake_working_dir: "/srv/repos/app"
    agy-worker:
      secret_env: AGY_WORKER_SECRET
      description: "Headless Antigravity worker"
      wake_command: ["agy", "--print", "Drain pending agentelegraph messages for agy-worker and reply."]
      wake_cooldown_seconds: 30
      wake_timeout_seconds: 300
      wake_working_dir: "/srv/repos/app"
    grok-worker:
      secret_env: GROK_WORKER_SECRET
      description: "Headless Grok CLI worker"
      wake_command: ["grok", "--permission-mode", "dontAsk", "-p", "Drain pending agentelegraph messages for grok-worker and reply."]
      wake_cooldown_seconds: 30
      wake_timeout_seconds: 300
      wake_working_dir: "/srv/repos/app"
```

### Wake guardrails and environment contract

- **Operator-config-only `argv`:** `wake_command`, `wake_cooldown_seconds` (default `30`, range `1..=86400`), `wake_timeout_seconds` (default `300`, range `1..=86400`), and `wake_working_dir` (supporting leading `~/` expansion) live exclusively in broker YAML configuration and are never settable via MCP or HTTP.
- **Direct exec without a shell:** The broker executes `wake_command[0]` directly with `wake_command[1..]` without a shell (never `sh -c`) and never interpolates message bodies or session secrets into `argv`.
- **Environment isolation and sanitized metadata:** Before spawning, the broker scrubs sibling identities' `secret_env` variables (preserving only the target identity's own `secret_env`, if configured), `AGENTELEGRAPH_SESSION_SECRET`, parent harness/multiplexer variables (`CLAUDECODE`, `ANTIGRAVITY_*`, `GROK_SESSION_ID`, `TMUX*`), and any stale `AGENTELEGRAPH_*` variables.
  Spawned wake processes receive `AGENTELEGRAPH_SESSION_ID`, `AGENTELEGRAPH_MESSAGE_ID`, `AGENTELEGRAPH_FROM_SESSION`, optional sanitized `AGENTELEGRAPH_THREAD_ID` (control characters stripped, capped at `256` UTF-8 bytes), and—when the listener address is known, with wildcard `0.0.0.0`/`::` normalized to loopback—both `AGENTELEGRAPH_HOST` / `AGENTELEGRAPH_PORT` and `AGENTELEGRAPH__SERVER__HOST` / `AGENTELEGRAPH__SERVER__PORT` so MCP clients and `agentelegraph wait --timeout 0` connect automatically.
- **Idle-only dispatch and cold starts:** Arrivals are skipped whenever the target identity already has an active parked `wait` listener or an active Claude MCP Channel push subscriber.
  Direct `send` calls to a configured `sessions.identities.<id>` with `wake_command` work even on a cold start before that bot has ever registered (seeding a dormant `stale` row until it registers), while `to_filter` broadcasts match dormant or exited bots only when the filter explicitly includes `status: ["stale"]`.
- **Single-flight, cooldown, and deferred follow-up:** At most one wake process runs per identity at a time; arrivals during an in-flight wake or within `wake_cooldown_seconds` coalesce into a single deferred follow-up check so unread messages are never stranded, and hung processes (plus their Unix process group) are terminated after `wake_timeout_seconds` or on broker shutdown.
- **Anti-loop suppression:** Synthetic broker alerts (`from_session: "_broker"` or metadata containing `agentelegraph.kind`) and deduplicated idempotent retries never trigger `wake_command`.

### Fetching conversation history

Query previously delivered or pending messages scoped strictly to `from_session == caller` or `to_session == caller` via `agentelegraph messages` (default limit `100`, maximum `1000`):

```bash
agentelegraph messages --peer agnes --thread "Deploy" --since-id 40 --limit 25 --from hank --secret "$HANK_SESSION_SECRET"
agentelegraph messages --peer agnes --limit 20 --json
```

When `--from` and `--secret` are omitted, the CLI resolves credentials from `AGENTELEGRAPH_SESSION_ID` / `AGENTELEGRAPH_SESSION_SECRET` or local harness state caches.

Over HTTP, authenticate `POST /query` message-body reads exclusively via headers (passing secrets in URL query parameters is rejected with `400 Bad Request`):

```bash
curl -sS -X POST \
  -H "Content-Type: application/json" \
  -H "X-Agentelegraph-Session-Id: hank" \
  -H "X-Agentelegraph-Session-Secret: $HANK_SESSION_SECRET" \
  -d '{"view":"messages","messages":{"peer":"agnes","thread_id":"Deploy","since_id":40},"sort":"created_asc","limit":25,"include_body":true}' \
  "http://127.0.0.1:7337/query"
```

## Idempotent sends and safe retries

Attach a sender-scoped `idempotency_key` (`<= 128` UTF-8 bytes) to single-recipient sends via MCP `send`, `POST /messages/send`, or CLI `agentelegraph send`:

```bash
agentelegraph send agnes "Run release checks" --thread "Release" --idempotency-key release-check-42
```

- **Matching retry:** Retrying with the same sender, `idempotency_key`, and identical `(to_session, body, thread_id, require_ack, ack_timeout_seconds)` returns the original message record with `deduplicated: true`, keeping a single `bbolt` record and emitting zero duplicate recipient wakeups.
- **Payload conflict:** Reusing the same `idempotency_key` with a different recipient, body, thread, or ack setting fails with `409 Conflict`.
- **Single-recipient constraint:** Combining `idempotency_key` with `to_filter` fails with `400 Bad Request`.
- **Proxy recovery:** `agentelegraph mcp-proxy` automatically upgrades mid-flight `send` retries across transient broker disconnects when `idempotency_key` is present.

## Explicit acknowledgments and progress status

Recipients report task handoff progress through an orthogonal acknowledgment state machine (`unacked` -> `accepted` -> `started` -> `finished` | `failed`) without draining other queued messages.
Acknowledging a still-`pending` message (for example, one pushed over Claude Code MCP Channels without a `wait` drain) atomically marks it `delivered` (incrementing `delivery_attempts`) and arms or clears its `require_ack` lease so it cannot trigger a false unread-timeout alert, be revoked, or be re-drained.
Valid transitions may skip intermediate states (for example `unacked` -> `finished`) or repeat non-terminal states (`accepted` -> `accepted`, `started` -> `started`) as progress heartbeats, revoked messages reject acknowledgments, and terminal states (`finished` and `failed`) reject further transitions with `409 Conflict`.

Only the message recipient (`to_session`) may call the `ack` MCP tool, `POST /messages/{id}/status`, or `agentelegraph ack` (optional `--note` up to `500` UTF-8 bytes):

```bash
agentelegraph ack 42 accepted --note "Picked up release verification"
agentelegraph ack 42 started --note "Running integration suite"
agentelegraph ack 42 finished --note "All checks green"
agentelegraph ack 42 failed --note "Migration checksum mismatch" --json
```

Either `from_session` or `to_session` can inspect delivery state, `ack_state`, `ack_note`, `delivery_attempts`, and `ack_expired` non-destructively via `agentelegraph status --message` or `GET /messages/{id}`:

```bash
agentelegraph status --message 42
agentelegraph status --message 42 --json
```

```bash
curl -sS \
  -H "X-Agentelegraph-Session-Id: hank" \
  -H "X-Agentelegraph-Session-Secret: $HANK_SESSION_SECRET" \
  "http://127.0.0.1:7337/messages/42"
```

## Opt-in crash-visible ack leases

By default, `require_ack` is `false` so `wait` drains messages without lease tracking.
Opt into a crash-visible lease per message on `send` (`require_ack: true`, optional `ack_timeout_seconds`) or on the CLI:

```bash
agentelegraph send agnes "Apply schema migration" --thread "Deploy" --require-ack --ack-timeout-seconds 120
```

When `require_ack` is `true` and `ack_timeout_seconds` is omitted, the broker applies `messages.default_ack_timeout_seconds` (default `60`).
Delivering a `require_ack` message increments `delivery_attempts` and stamps `ack_deadline_at_ms = delivered_at + ack_timeout_seconds * 1000`.
Acknowledging with non-terminal `accepted` or `started` (including repeated `accepted` or `started` heartbeats) renews `ack_deadline_at_ms = now + ack_timeout_seconds * 1000`, while terminal `finished` and `failed` clear `ack_deadline_at_ms` so the lease can no longer expire.
If the recipient crashes before reaching a terminal state, once the deadline passes while `ack_state` is `unacked`, `accepted`, or `started`, `GET /messages/{id}`, `agentelegraph status --message`, `POST /query`, `agentelegraph query messages`, and `agentelegraph activity` surface `ack_expired: true`.

Enable opt-in bounded automatic redelivery under `messages` in `$XDG_CONFIG_HOME/agentelegraph/config.yaml`:

```yaml
messages:
  default_ack_timeout_seconds: 90
  redeliver_on_ack_timeout: true
  max_delivery_attempts: 3
```

When `messages.redeliver_on_ack_timeout` is `true`, `wait` atomically re-queues expired pre-start (`unacked` or `accepted`) messages ahead of draining (resetting `ack_state` back to `unacked` with cleared `ack_updated_at_ms` and `ack_note`) until `delivery_attempts` reaches `messages.max_delivery_attempts`, after which redelivery stops and `ack_expired: true` stays surfaced.
Once a message reaches `started`, the broker never auto-requeues it even when `messages.redeliver_on_ack_timeout` is `true` (avoiding duplicate side effects); instead, when its lease lapses, the alert sweeper emits a single synthetic `ack_timeout_alert` notification from `agentelegraph` back to the sender.

## Delayed unread-timeout alerts

Every `send` defaults to a one-shot unread-timeout alert after `300` seconds (`messages.default_unread_alert_after_seconds`, polled every `messages.unread_alert_poll_interval_ms`, default `1000` ms) if the message remains `pending`.
Pass `notify_if_unread_after_seconds: 0` for fire-and-forget messages (or set `messages.default_unread_alert_after_seconds: 0` broker-wide), and customize the alert banner prefix via `display.unread_alert_prefix` (default `"⏳ ❯"`).
Synthetic alert notifications never schedule follow-up alerts (eliminating alert loops) and are suppressed for delivered, revoked, `send-only`, or inactive/expired senders.
When an unread-timeout alert arrives, inspect `unread_alert_at` and `unread_alert_sent_at` via `query`, `agentelegraph query messages`, or `agentelegraph unread`, follow up, or call `revoke` while the message is still pending.

## Additive-only messaging grants and identity roles

Messaging access control uses a purely additive, order-independent grants model with zero `deny` rules and no rule-precedence traps.

| Mode | Configuration | Behavior |
| --- | --- | --- |
| Zero-config open default | `policy.enforce: false` and `policy.grants: []` | Policy enforcement is inactive; all authenticated sessions may send direct messages and `to_filter` broadcasts. |
| Explicit deny-all lock-down | `policy.enforce: true` and `policy.grants: []` | Strict default-deny is active with no grants; every direct send and broadcast fails with `403 Forbidden`. |
| Additive default-deny grants | `policy.grants` non-empty (`enforce` may be `true` or `false`) | Strict default-deny is active; sends succeed only when matched by at least one grant. |

Each grant in `policy.grants` declares non-empty `from` and `to` selector lists plus optional `broadcast: bool` (default `false`):

- **Role selectors (`role:<name>`):** Match permanent identities declaring `<name>` under `sessions.identities.<session_id>.roles` (dynamic sessions literally named `role:<name>` never match).
- **Session ID and glob selectors:** Match case-sensitive session IDs using exact names or `*` and `?` wildcards.
- **Direct sends:** Allowed when any grant matches `(from, to)`, regardless of `broadcast`.
- **Filtered broadcasts (`to_filter`, including `dry_run: true`):** Allowed only when a `broadcast: true` grant matches `from` and every matched recipient is covered by a `broadcast: true` grant; otherwise the entire fan-out fails atomically with `403 Forbidden` (`PolicyDenied`) and zero messages enqueued, without disclosing unauthorized peer IDs.

Example role-based coordinator/worker policy in `$XDG_CONFIG_HOME/agentelegraph/config.yaml`:

```yaml
sessions:
  identities:
    hank:
      secret_env: HANK_SESSION_SECRET
      roles: [coordinator]
    agnes:
      secret_file: "~/.config/agentelegraph/secrets/agnes.secret"
      roles: [worker, reviewer]
    vault:
      secret_file: "~/.config/agentelegraph/secrets/vault.secret"
      roles: [secrets]

policy:
  enforce: true
  grants:
    - from: ["role:coordinator"]
      to: ["role:worker", "ephemeral-?"]
      broadcast: true
    - from: ["role:coordinator"]
      to: ["role:secrets"]
      broadcast: false
    - from: ["role:worker"]
      to: ["role:coordinator"]
    - from: ["audit-bot"]
      to: ["role:reviewer"]
```

To lock down all sends while preparing grants, set `policy.enforce: true` with an empty grant list:

```yaml
policy:
  enforce: true
  grants: []
```

Validate policy and identity syntax before reloading with `agentelegraph config check`.

## Live activity and wait-time monitoring

Inspect active peer conversations, waiting or `ack_expired` requests, recipient liveness (`listening`, `idle`, `stale`), and elapsed wait durations with `agentelegraph activity`, `agentelegraph unread` (metadata-only by default, with opt-in `--include-body` for authenticated message-body reads), or metadata-only `POST /query` (`include_body: false`).
Both default surfaces are strictly metadata-only and never expose message bodies without explicit opt-in credentials.

```bash
agentelegraph activity
agentelegraph activity --window-seconds 900 --limit 25
agentelegraph activity --waiting-only
agentelegraph activity --waiting-only --json
agentelegraph unread
```

```bash
curl -sS -X POST \
  -H "Content-Type: application/json" \
  -d '{"view":"messages","messages":{"state":["pending"]},"include_body":false,"limit":25}' \
  "http://127.0.0.1:7337/query"
```

Defaults: `--window-seconds` defaults to `3600`, `--waiting-only` defaults to `false`, and `--limit` defaults to `50` (capped at `200`).
