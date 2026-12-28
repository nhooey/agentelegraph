---
state: proposed
needs:
  - unread-awareness-and-handoff-goal
  - antigravity-hooks-top-level-naming
---

# Unread awareness resolution and plugin hygiene

Eliminate false `0s ago` unread-outbound footers on `send` while keeping the agent immediately informed in structured JSON when a peer does not consume a message, close the visual loop with a one-time resolution line whenever an unread outbound warning is actually printed to the user, and bring the Antigravity plugin's `hooks.json` into strict `agy plugin validate --strict` compliance.

| Before | After |
| --- | --- |
| `send` computes `caller_awareness` before an active in-process `wait` task wakes to drain, so every `send` to a `listening` peer reports `state: "pending"` and prints `⏳ Unread outbound (1) ... (listening, 0s ago, alert in 5m)` | Bounded in-broker waiter handoff lets immediately-consumed sends report `state: "delivered"` with zero `pending_outbound`, and `display.outbound_unread_min_age_seconds` defaults to `30` so unconsumed sends notify the agent in JSON without printing `0s ago` noise to the user |
| Any `⏳ Unread outbound` footer or `⏳ ❯` unread-timeout alert printed to the terminal stays visually unresolved after the peer reads or the sender revokes the message | Surfaced unread messages persist `unread_surfaced_at` (migration `0016`) and emit a one-time `✅ Read` (with elapsed duration) or `↩️ Revoked` resolution in `caller_awareness` once resolved, leaving silently delivered messages noiseless |
| `plugins/antigravity/hooks.json` wraps events under Claude-style top-level `"hooks"`, triggering an `agy plugin validate --strict` warning | `plugins/antigravity/hooks.json` declares a top-level `"agentelegraph"` hook group passing `agy plugin validate --strict` cleanly |

**Scope:** UX reliability, broker/storage contract refinement, and plugin validation hygiene · Targets `nhooey/agentelegraph` broker, SQLite/in-memory stores (reserving migration `0016`), display IR, defaults/docs, and `plugins/antigravity/` · Fully independent of Plan 15.

## Decisions needed

| Decision | Recommended default | Blocks | Details in `_1-decisions.md` |
| --- | --- | --- | --- |
| Active read-receipt notification when a full `⏳ ❯` unread-timeout alert is later read | Piggybacked one-time resolution in `caller_awareness` by default (zero extra LLM turns), with no active idle-wakeup push unless opted in later | `closed-loop-unread-resolution-tracking` | [Piggybacked versus active unread resolution delivery](_1-decisions.md#piggybacked-versus-active-unread-resolution-delivery) |
| Bundling a plugin icon in `plugins/antigravity/plugin.json` | Fix `hooks.json` top-level naming first; add `"logo": "assets/logo.svg"` only if desired in the same leaf | `antigravity-hooks-top-level-naming` | [Antigravity plugin strict validation and logo](_1-decisions.md#antigravity-plugin-strict-validation-and-logo) |

## Desired state

- Sending a message to a peer with an active in-process `wait` listener completes a bounded handoff (`<= 50 ms`) so immediately-consumed messages return `state: "delivered"` and empty `pending_outbound`, while unconsumed sends immediately notify the agent via `state: "pending"` and raw `caller_awareness.pending_outbound` JSON.
- Shipped default `display.outbound_unread_min_age_seconds` is `30` (overridable in user YAML), keeping human-visible `⏳ Unread outbound` footers quiet on `0s ago` transient states while preserving full agent JSON visibility.
- Whenever a pending outbound message is actually surfaced to the human as unread (either rendered in an `⏳ Unread outbound` footer past `min_age_seconds` or emitted as a fired `⏳ ❯` unread-timeout alert), the broker persists `unread_surfaced_at` and emits a one-time `✅ Read` (with total wait duration) or `↩️ Revoked` resolution in `caller_awareness` once the message is delivered or revoked.
- `plugins/antigravity/hooks.json` uses a top-level named `"agentelegraph"` group instead of Claude-style `"hooks"`, with matching `src/setup/mod.rs` tests and clean `agy plugin validate --strict` hook validation.

### Check

- Broker and MCP integration tests prove `send` to a parked `wait` listener returns `delivered` with zero `pending_outbound`, `send` to an `idle` peer returns `pending` with immediate `caller_awareness.pending_outbound` JSON and no rendered footer under the default `30s` `min_age`, and aging past `min_age` prints `⏳ Unread outbound` followed by exactly one `✅ Read` (or `↩️ Revoked`) resolution after delivery/revocation.
- `store_differential` proptest validates exact parity between `SqliteStore` (migration `0016`) and `InMemoryStore` for `unread_surfaced_at`, `unread_resolved_notified_at`, and `resolved_outbound`.
- `agy plugin validate --strict plugins/antigravity` reports zero `hooks.json` warnings, and `cargo test`, `cargo clippy --all-targets`, and `nix flake check` pass cleanly.

## Scope boundaries

### Non-Goals

- **Cross-machine store-and-forward federation:** separate future roadmap item; this plan operates within a single broker's SQLite/in-memory store.
- **Unconditional read receipts for every message:** normal messages that were never displayed as unread to the user must never emit `✅ Read` lines.
- **xAI Grok support and README vendor matrix restructure:** owned by [15 xAI Grok support and README restructure](../15%20xAI%20Grok%20support%20and%20README%20restructure/_0-overview.md).

### Rabbit Holes

> [!WARNING]
> Do not block `send` indefinitely waiting for a recipient's `wait` task; bound the in-broker handoff strictly (`<= 50 ms`) and wake via `tokio::sync::Notify` (never polling loops or sleeps) so cancelled or wedged listeners add zero tail latency.
> Do not trigger `wake_command`, Claude channel push loops, or extra LLM turns when resolving a previously surfaced unread message unless explicitly opted into; piggybacked `caller_awareness.resolved_outbound` guarantees zero token overhead.

## Architecture and domains

```mermaid
flowchart LR
  H["01 In-broker send handoff & 30s min-age"] --> R["02 Closed-loop unread resolution (0016)"]
  A["02 Antigravity hooks.json top-level naming"]
```

| Domain | Owns | Overview |
| --- | --- | --- |
| 01 Unread awareness and handoff | Bounded `WakeupHub` delivery handoff, `display.outbound_unread_min_age_seconds: 30` default, migration `0016`, `resolved_outbound` DTO/IR, and `store_differential` parity | [01 Unread awareness and handoff](01%20Unread%20awareness%20and%20handoff/_0-overview.md) |
| 02 Antigravity plugin strict validation | Top-level named `"agentelegraph"` hook group in `plugins/antigravity/hooks.json`, setup test parity, and strict validation | [01 Antigravity hooks top-level naming](02%20Antigravity%20plugin%20strict%20validation/01%20Antigravity%20hooks%20top-level%20naming.md) |

- **Settled ADRs, reuse-ladder verification, and open decisions:** [`_1-decisions.md`](_1-decisions.md)
