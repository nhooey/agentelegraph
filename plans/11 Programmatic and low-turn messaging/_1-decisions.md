# Programmatic and low-turn messaging decisions

This document records the design trade-offs, live-verified Antigravity platform constraints, and honest Alternatives Considered behind [Programmatic and low-turn messaging](_0-overview.md).

## 1. HTTP pre-registration and lazy MCP session binding

Hook subprocesses (`SessionStart`, `PreInvocation`, `UserPromptSubmit`) run outside the harness's Streamable HTTP MCP connection and do not hold an `Mcp-Session-Id` or `Peer<RoleServer>`.
Exposing `POST /sessions/register` on the loopback HTTP server lets hooks register directly through `BrokerService::register` and persist `session_secret` locally (`0o600`), while deferring `Mcp-Session-Id` binding to the first MCP tool call authenticated with that cached secret.

| Option | Strengths | Concrete constraint rejecting it |
| --- | --- | --- |
| **Loopback `POST /sessions/register` + `PreToolUse` secret injection (chosen)** | Eliminates Turn 1 `register` for `on-demand`/`send-only`, supplies `active_peers` and `unread_count` before Turn 1, reuses `BrokerService::register` directly, and binds `Mcp-Session-Id` lazily on the first authenticated MCP call (`wait_for_message`, `send_message`, or `revoke_message`). | Claude Code `listen` mode still requires one MCP call to attach `Peer<RoleServer>` for `notifications/claude/channel`, and `agy` requires fixing `PreToolUse` `"updatedInput"` to `"overwrite"`. |
| **MCP-only registration from hooks via `McpHttpClient`** | Requires no HTTP endpoint outside `/mcp`. | Creates a throwaway `Mcp-Session-Id` that is discarded when the hook exits, leaving `mcp_sessions` rows orphaned unless followed by `DELETE /mcp` (which marks the session exited and cancels waiters), adding protocol churn for zero benefit. |
| **Keep registration strictly inside Turn 1 LLM tool calls** | Simplest server surface with zero hook HTTP calls. | Wastes 1–2 LLM turns plus sandbox retries on `agentelegraph session-title` on every session launch and every manual `/agentelegraph register as "<name>"`. |

### Antigravity `PreToolUse` `"overwrite"` and `PreInvocation` `terminate`

Live inspection of Antigravity's customization documentation (`agy-customizations/docs/hooks.md`) shows two concrete hook-contract constraints:

- **`PreToolUse` argument mutation uses `"overwrite"`, not `"updatedInput"`:** Antigravity parses hook stdout strictly with protojson and ignores unknown keys while still honoring valid `decision` values, whereas `"overwrite"` performs a shallow top-level merge into `toolCall.args`.
  Replacing `"updatedInput"` with `"overwrite"` in `HookDecision::to_antigravity_pre_tool_use_json` unlocks real secret and field injection in Antigravity without waiting for any upstream change.
- **`PreInvocation` `"terminationBehavior": "terminate"` + `metadata.user_markdown` version caveat:** Antigravity CLI versions prior to `1.5.29` panic in protobuf field scrubbing when a `PreInvocation` hook combines `terminationBehavior: "terminate"` with `systemMessage.metadata.user_markdown`.
  `PreInvocation` therefore gates zero-turn termination behind canary verification or an explicit opt-in config flag while unconditionally performing title sync, mux sync, state caching, and HTTP pre-registration before Turn 1.

## 2. Broker-restart reconnect proxy topology (`agentelegraph mcp-proxy`)

Graceful broker shutdown drains parked `wait_for_message` calls with `broker_restarting: true` and cancels SSE streams, waking the LLM in every listening session across the machine.

| Option | Strengths | Concrete constraint rejecting it |
| --- | --- | --- |
| **Per-harness stdio proxy `agentelegraph mcp-proxy` (chosen)** | Supported natively by Antigravity CLI (`McpStdioServer`), Claude Code, Codex, and OpenCode; requires zero extra `launchd` daemon or second TCP port; binds process lifetime automatically to the harness via stdin EOF (yielding immediate waiter cancellation on `/exit`); transparently shields both parked `wait_for_message` and `notifications/claude/channel` SSE streams across broker restarts. | Adds ~4 MB RSS per open harness session and requires verifying via canary that Antigravity CLI honors per-tool `eager`, `background: "always"`, and `timeoutSeconds: -1` overrides on `command` (stdio) entries in `mcp_config.json`. |
| **Shared local Streamable HTTP proxy daemon (`--http --port <N>`)** | Single process across all sessions; preserves `url` entries in `mcp_config.json`. | Introduces a second supervised service that itself restarts on Nix switches and upgrades (re-creating the restart wakeup problem), requires managing a second loopback port, and loses per-harness stdin EOF exit detection. |
| **Broker-side `SO_REUSEPORT` or file-descriptor handoff hot reload** | Avoids adding any proxy layer between harnesses and the broker. | Active HTTP/SSE connections carrying in-memory `rmcp` transport state and `WakeupHub` waiters cannot be serialized across process `exec`, so parked `wait_for_message` streams still drop on restart. |
| **Wait for upstream harness-native MCP reconnect** | Zero proxy code in `agentelegraph`. | Upstream harnesses treat `broker_restarting: true` as a completed tool call and transport drops as tool errors, waking the LLM; no upstream harness understands `agentelegraph`'s `session_secret` re-bind contract. |

### Safe retry boundary inside `agentelegraph mcp-proxy`

Transparent reconnection must never duplicate non-idempotent side effects:

- **Always safe to resume or retry transparently:** `wait_for_message` / `wait` (atomic SQLite drain; resumes with remaining bounded timeout or `-1`), `register` (idempotent refresh with cached `session_secret`), `list_sessions` / `query` (strictly read-only), `revoke_message` / `revoke` (idempotent on already-revoked message ID), and `GET /mcp` SSE subscription for `notifications/claude/channel`.
- **Retry only before request transmission:** `send_message` / `send` may retry after `/healthz` recovery only when the failure occurred prior to connecting or transmitting bytes (`ECONNREFUSED` before write); once bytes cross the socket, a mid-flight disconnect surfaces an error to the caller so messages already committed to SQLite are never duplicated.

## 3. Synchronous request/reply design

Synchronous peer queries (`ask` a peer and await its answer) currently consume two turns (`send_message` followed by `wait_for_message`).

| Option | Strengths | Concrete constraint rejecting it |
| --- | --- | --- |
| **Optional `wait_reply_seconds` on `send_message` / `send` with scoped reply waiter (chosen)** | Preserves the strict five-tool MCP catalog cap, adds only ~47 serialized bytes to the flat Draft 2020-12 schema, and uses a non-superseding `WakeupHub` reply waiter plus atomic `drain_matching_reply` so background `listen` waiters stay parked undisturbed. | Valid only for single-recipient, non-`dry_run` sends; multi-recipient fan-out queries still use `send` + `wait`. |
| **Dedicated sixth MCP tool (`ask_peer` / `request_reply`)** | Separates one-way send from synchronous RPC at the tool-name level. | Violates the strict five-tool MCP catalog cap and pushes serialized tool definitions toward Antigravity CLI's 20k-token customization eviction threshold. |
| **Keep two-turn `send_message` + `wait_for_message`** | Zero broker changes. | Doubles turn latency and token cost for every synchronous coordinator-to-worker question, and risks `wait_for_message` draining unrelated messages or superseding a parked listener. |

## 4. Zero-echo programmatic rendering and Plan `04` boundary

Verbatim echoing of `rendered` Markdown cards wastes LLM output tokens on every broker action.

- **Ownership split with [Uniform query and outbound status](../04%20Uniform%20query%20and%20outbound%20status/_0-overview.md):** Plan `04` owns quoted-metadata `toolSummary` templates on the consolidated five-tool catalog (`register`, `query`, `send`, `revoke`, `wait`) and `CommandEnvelope<T>` / `caller_awareness`.
  Plan `11` owns `echo_rendered: false` suppression of redundant `rendered` Markdown strings plus harness-native card rendering in Antigravity (`metadata.user_markdown`), Claude Code (`PostToolUse` `systemMessage`), and OpenCode (TUI toast).
- **Why Antigravity uses a local display side-buffer read by `PostInvocation` / `PreInvocation`:** documented Antigravity `PostToolUse` hooks do not receive the original tool result on stdin and support only `overwriteResult`, not `injectSteps`.
  `SessionStart`, `PreInvocation`, and `PostInvocation` do support `injectSteps` with `systemMessage: ""` and `metadata.user_markdown`, so hooks and `mcp-proxy` write completed cards to an owner-only per-conversation pending-display queue that `PostInvocation` / `PreInvocation` flushes inline with zero model tokens.

## 5. Event-driven push delivery for Antigravity: live capability audit

Live verification against Antigravity's builtin customization docs (`agy-customizations`, `conversations`, `antigravity-guide`), the installed `agy` CLI (`1.5.26`), and public `antigravity.google/docs/*` pages establishes the exact surface capabilities:

| Antigravity surface / API | Documented capability | Can asynchronously wake an idle `agy` CLI conversation? | Constraint |
| --- | --- | --- | --- |
| `product.v1.ConversationService` | `CreateConversation`, `ListConversations`, `GetConversation`, `UpdateConversation`, `DeleteConversation` | ❌ | No documented `SendMessage` or step-injection RPC for existing conversations. |
| Antigravity MCP (`mcp_config.json`) | Stdio and Streamable HTTP tools, resources, prompts, MCP Apps (`ui://`), `notifications/tools/list_changed` | ❌ | No documented server-push channel capability equivalent to Claude Code's `claude/channel`. |
| Antigravity Hooks (`hooks.json`) | Synchronous `SessionStart`, `PreInvocation`, `PostInvocation`, `PreToolUse`, `PostToolUse`, `Stop` | ❌ | Execute synchronously only during an active turn or lifecycle hook; cannot wake `RUN_STATE_IDLE` externally. |
| Antigravity Sidecars (`sidecar.json` + `agentapi`) | Managed background daemons with `agentapi new-conversation` and `agentapi send-message <conversation_id> <prompt>` | ❌ (CLI)<br/>⚠️ (App 2.0 only) | Documented exclusively for Antigravity App (desktop); unsupported in `agy` CLI and IDE extensions, and requires user opt-in in `~/.gemini/config/config.json`. |
| `agy --input-format stream-json` / `agy acp` | Non-interactive print-mode NDJSON stream (`-p`) and Agent Client Protocol stdio server | ❌ | Does not attach to an interactive terminal TUI conversation. |
| Parked MCP `wait_for_message` (`background: "always"`) + `mcp-proxy` | Reactive wakeup when a background tool completes | ✅ (via parked task) | Occupies one background task slot, requires re-parking per message cycle, and triggers the upstream `agy` `/exit` hang bug (mitigated by `ExitBannerWatcher` and `mcp-proxy` stdin-EOF cancel). |

### Ideal end state versus accepted compromise

- **Ideal end state:** Antigravity CLI supports either native MCP push channels (reusing `agentelegraph`'s `GET /mcp` SSE transport via `PushChannelRegistry`) or a documented local message-injection API (`ConversationService` or CLI sidecar/`agentapi`), eliminating parked `wait_for_message` background tasks, per-message re-parking, and the PTY `ExitBannerWatcher` workaround.
- **Shipped compromise:** `agy` CLI keeps parked `wait_for_message(background: "always")` upgraded with `SessionStart`/`PreInvocation` pre-registration, `mcp-proxy` zero-LLM restart shielding, and zero-echo `metadata.user_markdown` rendering, while Antigravity App users can opt into a `sidecar.json` `agentapi send-message` bridge and `check-agy-workarounds` tracks upstream `agy` CLI capabilities until the ideal node (`antigravity-native-push-delivery`) becomes actionable.
