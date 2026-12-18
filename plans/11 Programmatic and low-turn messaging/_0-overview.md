---
state: proposed
needs:
  - http-registration-and-client
  - antigravity-hook-pre-registration
  - cross-harness-pre-registration
  - race-free-parallel-register-and-wait
  - single-call-wait-autoregister-hooks
  - stdio-mcp-reconnect-proxy
  - proxy-plugin-wiring-and-canary
  - synchronous-send-and-reply
  - http-write-endpoints-and-cli-fast-paths
  - programmatic-display-and-zero-echo
  - agy-push-and-hook-canaries
  - broker-push-channels-and-app-sidecar
  - antigravity-native-push-delivery
observed-commit: 9c9f6b6
---

# Programmatic and low-turn messaging

## Observed state

Twelve of the thirteen workstreams in this plan are already implemented on `master` (`registration/*`, `concurrency/*`, `proxy/*`, `fast-paths/*`, `rendering/*`, `push/agy-push-and-hook-canaries`, and `push/broker-push-channels-and-app-sidecar`):

- **Implemented low-turn paths:** loopback HTTP `POST /sessions/register`, `POST /messages/send`, `POST /messages/wait`, and `POST /messages/revoke` with CLI fast paths (`src/cli/broker/{send,wait,revoke}.rs`), Antigravity `PreToolUse` `"overwrite"` and async `PreInvocation` title sync, cross-harness pre-registration, per-connection `BindBarrier`, `agentelegraph mcp-proxy` reconnect recovery, synchronous `wait_reply_seconds` with scoped reply waiters (`drain_matching_reply`), zero-echo programmatic display (`metadata.user_markdown` and Claude `PostToolUse` `systemMessage`), `PushChannelRegistry` with an opt-in Antigravity App `agentapi` sidecar bridge, and three-state capability canaries in `workarounds/harness/antigravity/`.
- **Remaining upstream-gated gap (parked listeners in Antigravity CLI):** live documentation still confirms that Antigravity's `product.v1.ConversationService` exposes only `CreateConversation`, `ListConversations`, `GetConversation`, `UpdateConversation`, and `DeleteConversation` (no message-injection RPC), Antigravity MCP documents no server-push channel equivalent to Claude Code's `claude/channel`, and Antigravity Sidecars (`sidecar.json` with `agentapi send-message`) remain supported only in Antigravity App rather than `agy` CLI, keeping `antigravity-native-push-delivery` open until upstream ships a documented push capability.

## Non-goals

- Replacing `list_sessions` and `GET /sessions` with the unified `query` tool, `POST /query`, `agentelegraph query` / `messages` / `unread`, `CommandEnvelope<T>`, and quoted-metadata `toolSummary` templates belongs to [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md); this plan never duplicates `POST /query`, `agentelegraph query`, or `toolSummary` templates, and adds only complementary write/wait endpoints, `wait_reply_seconds`, reconnect proxying, and zero-echo rendering.
- Delayed unread timeout alerts and background alert sweepers belong to [Unread timeout alerts](../05%20Unread%20timeout%20alerts/_0-overview.md).
- Persisting `conversation_id` and extensible session `metadata` in SQLite, `RegisterParams`, and discovery responses belongs to [Peer conversation ID and transcript metadata](../10%20Peer%20conversation%20ID%20and%20transcript%20metadata/_0-overview.md); this plan forwards `conversation_id` when that schema is present and degrades cleanly without it.
- Extracting external multiplexer or storage plugin processes belongs to [Plugin runtime and config](../06%20Plugin%20runtime%20and%20config/_0-overview.md), [Multiplexer plugins](../07%20Multiplexer%20plugins/_0-overview.md), and [Storage plugins](../08%20Storage%20plugins/_0-overview.md); this plan requires zero SQLite schema migrations.
- Probing or calling undocumented Antigravity language-server RPCs, bypassing terminal sandboxes, or spoofing harness internals is strictly out of scope.

## Rabbit holes

> [!WARNING]
> Do not exceed the flat Draft 2020-12 serialized catalog byte budget (`<= 4,500 B` across Plans `04`, `10`, and `12`, zero `$defs`, `$ref`, `oneOf`, or `anyOf`), or Antigravity CLI's 20k-token customization budget will silently evict `agentelegraph` tools.

- Do not blindly auto-retry non-idempotent `send_message` calls inside `agentelegraph mcp-proxy` after a mid-flight disconnect, or messages already committed to SQLite will be delivered twice; restrict transparent retry to pre-connect failures, idempotent `register` with `session_secret`, read-only queries, and atomic `wait_for_message` drains.
- Do not let a synchronous `send_message(..., wait_reply_seconds: N)` call register a normal waiter in `WakeupHub::register_waiter`, because `WakeupHub` supersedes and cancels any already-parked background `wait_for_message` listener for the same session.
- Do not combine `terminationBehavior: "terminate"` with `systemMessage.metadata.user_markdown` in Antigravity `PreInvocation` without version gating or canary verification, because Antigravity CLI releases prior to `1.5.29` panic in protobuf scrubbing when both fields appear together.
- Do not block registration, concurrency, reconnect-proxy, fast-path, or zero-echo work on upstream Antigravity push-channel support; keep all non-blocked workstreams independently shippable while tracking true `agy` CLI push delivery via an explicit compromise node and three-state canary probe.

## Architecture and domain split

Rationale, protocol comparisons, and honest Alternatives Considered live in [Architectural decisions](_1-decisions.md).
The plan splits into six orthogonal domains with zero SQLite migrations:

- **Registration:** add loopback HTTP `POST /sessions/register` and `BrokerClient::register_session`, fix Antigravity `PreToolUse` `"updatedInput"` to `"overwrite"`, pre-register from `SessionStart` and `PreInvocation` (syncing `ConversationService` title, mux title, and state cache on `/agentelegraph register as "<name>"` before Turn 1), and align Claude Code hooks, OpenCode's session-lifecycle plugin, and Codex `agentelegraph launch`.
- **Concurrency:** eliminate binding races on concurrent `register` + `wait_for_message` calls over the same `Mcp-Session-Id` via a per-connection `BindBarrier` and awaited `bind_mcp_session` persistence, and complete `PreToolUse` / `PostToolUse` hook support for single-call auto-registering `wait_for_message`.
- **Proxy:** ship `agentelegraph mcp-proxy`, a per-harness stdio-to-Streamable-HTTP MCP reconnect proxy that intercepts `broker_restarting: true` and transient disconnects, waits for `/healthz`, re-binds with cached `session_secret`, resumes parked `wait_for_message` and `notifications/claude/channel` SSE streams with zero LLM turns, and cancels waiters cleanly on stdin EOF.
- **Fast paths:** add optional `wait_reply_seconds` to `send_message` / `send` backed by a non-superseding scoped reply waiter and selective `drain_matching_reply`, add loopback HTTP write/wait endpoints plus zero-LLM CLI subcommands (`agentelegraph send`, `agentelegraph wait`, `agentelegraph revoke`), and tighten single-turn batched reply plus listener re-parking.
- **Rendering:** generalize programmatic display capabilities and `echo_rendered: false` across broker responses, render Markdown cards inline in Antigravity via `metadata.user_markdown` (with empty `systemMessage: ""`) and in Claude Code via `PostToolUse` `systemMessage`, and omit redundant `rendered` payloads when programmatic display is active while respecting Plan `04`'s `toolSummary` ownership.
- **Push:** add three-state Antigravity capability canaries (`overwrite`, `terminate` + `user_markdown`, MCP push channels, and Sidecars/`agentapi`), generalize `ChannelRegistry` into a multi-driver `PushChannelRegistry` with an opt-in Antigravity App sidecar bridge (`agentapi send-message`), and record native `agy` CLI push delivery as an upstream-gated ideal end-state node.

```mermaid
flowchart LR
  regHttp["registration: HTTP register and overwrite fix"]
  regAgy["registration: Antigravity hooks"]
  regCross["registration: Claude, OpenCode, Codex"]
  concBarrier["concurrency: BindBarrier"]
  concAuto["concurrency: wait auto-register hooks"]
  proxyCore["proxy: stdio MCP reconnect proxy"]
  proxyWire["proxy: plugin wiring and canary"]
  fastSync["fast-paths: synchronous send and reply"]
  fastCli["fast-paths: HTTP write and CLI fast-paths"]
  render["rendering: zero-echo programmatic display"]
  pushCanary["push: agy capability canaries"]
  pushDriver["push: PushChannelRegistry and App sidecar"]
  pushIdeal["push: Antigravity CLI native push (ideal)"]

  regHttp --> regAgy
  regHttp --> regCross
  regHttp --> concAuto
  concBarrier --> concAuto
  concBarrier --> proxyCore
  proxyCore --> proxyWire
  regHttp --> fastCli
  fastSync --> fastCli
  regAgy --> render
  proxyCore --> render
  pushCanary --> pushDriver
  pushDriver --> pushIdeal
  proxyWire --> pushIdeal
```

## Desired state

- **Zero- and one-turn registration across harnesses:**
  - `on-demand` and `send-only` sessions pre-register in hooks or launch wrappers with zero LLM turns (`SessionStart` / `PreInvocation` in Antigravity, `SessionStart` / `UserPromptSubmit` in Claude Code, plugin startup in OpenCode, and `agentelegraph launch` in Codex).
  - `listen` sessions register in zero LLM turns on OpenCode and at most one LLM turn on Antigravity CLI (single `wait_for_message` call or race-free parallel `register` + `wait_for_message`) and Claude Code (single MCP `register` attaching `PushChannelRegistry`), with Antigravity `PreInvocation` handling `/agentelegraph register as "<name>"` title synchronization before Turn 1 so `agentelegraph session-title` tool calls and sandbox retries are eliminated.
- **Race-free MCP session binding:** concurrent `register` and `wait_for_message` / `send_message` / `revoke_message` calls on one `Mcp-Session-Id` serialize deterministically through a per-connection `BindBarrier` with awaited SQLite persistence and full hook parity on auto-registering `wait_for_message`.
- **Zero-LLM restart recovery:** `agentelegraph mcp-proxy` shields active listeners and Claude Code channel streams across broker restarts and Nix switches with zero LLM wakeups, safe idempotency rules, and immediate waiter cancellation on client exit or stdin EOF.
- **One-call peer queries and CLI fast paths:** single-recipient `send_message` / `send` supports bounded `wait_reply_seconds` without superseding parked `listen` waiters, and `agentelegraph send`, `agentelegraph wait`, and `agentelegraph revoke` execute human- or script-initiated messaging over loopback HTTP with zero LLM turns while keeping Plan `04`'s `query` surface distinct.
- **Zero-echo programmatic rendering:** Antigravity hooks (`metadata.user_markdown`), Claude Code `PostToolUse` `systemMessage`, and OpenCode TUI toasts display broker cards programmatically with `echo_rendered: false` and omitted `rendered` Markdown strings, reserving verbatim skill echo for Codex and hookless fallbacks.
- **Honest, canary-tracked Antigravity push path:** `PushChannelRegistry` supports MCP push channels and an opt-in Antigravity App `agentapi` sidecar bridge, while `check-agy-workarounds` tracks upstream `agy` CLI capabilities so native push delivery can replace parked `wait_for_message` and `ExitBannerWatcher` as soon as upstream ships it.
- **Compact MCP catalog:** the MCP tool catalog remains flat Draft 2020-12 with zero `$defs`, `$ref`, `oneOf`, or `anyOf` and stays within `<= 4,500 B` across Plans `04`, `10`, and `12`.

### Check

- `cargo test` passes unit, storage, HTTP, MCP schema budget, `BindBarrier` concurrency, scoped reply-waiter, `mcp-proxy` restart-recovery, hook pre-registration, CLI fast-path, and zero-echo rendering tests.
- `agentelegraph config print-default` and `agentelegraph config schema` reflect all configuration additions with strict schema parity.
- `nix fmt` produces no diffs and `nix flake check` passes all Rust, Clippy, shell, module, plugin, and harness-permission checks.
- `nix run .#check-agy-workarounds -- --dry-run` enumerates all documented Antigravity capability canaries under the three-state exit contract (`0` still-broken/unsupported, `1` fixed/available, `2` inconclusive).
