---
state: implemented
needs:
  - antigravity-session-start
touches:
  - skills/agentelegraph/SKILL.md
  - src/launch/mod.rs
observed-commit: 114883f
---

# Evaluate optional flash_lite relay subagent for registration and listening

## Observed state

Across the four supported harnesses, inbound message delivery uses each harness's native non-blocking mechanism:

| Harness (tested version) | Native title mechanism | Inbound `listen` mechanism | Main-agent Turn 1 tool calls |
| --- | --- | --- | --- |
| Antigravity CLI (`agy` v1.5.23) | `session-title` CLI fallback (or `SessionStart` hook once `ANTIGRAVITY_LS_ADDRESS` is injected) | Main agent calls `register` + parks `wait_for_message(timeout_seconds: -1)` (`background: always`) | 2–3 (`session-title`, `register`, `wait_for_message`) |
| Claude Code (`claude` v2.1.335) | Native `--name <title>` CLI flag + `PreToolUse` parity | MCP Channels push (`notifications/claude/channel`, no parked tool call) | 1 (`register`) |
| OpenCode (`opencode` v2.4.4) | Plugin `session.update({ body: { title } })` | Plugin background secondary `wait_for_message` loop + TUI toast | 1 (`register`) |
| Codex (`codex` v0.173.0) | Rollout title check (`codex-check-session`) | Bounded `wait_for_message(timeout_seconds: N)` | 1–2 (`register`, optional wait) |

In Antigravity CLI, keeping `register` and parked `wait_for_message(timeout_seconds: -1)` in the main agent is simple, single-hop, and already handles reconnects (`broker_restarting: true`) and clean `/exit` cancellation via the PTY `ExitBannerWatcher`.
An alternative design has been proposed: spawning a dedicated `flash_lite` relay subagent on Turn 1 that owns `register` + parked `wait_for_message`, forwards inbound peer messages to the parent via `send_message`, and re-parks itself.

## Desired state

- **Recommendation: defer the `flash_lite` relay subagent** and keep `register` plus parked `wait_for_message(timeout_seconds: -1)` directly in the Antigravity main agent, paired with `SessionStart` title synchronization (once upstream `agy` injects `ConversationService` env vars into hooks) and pre-launch collision prompting.
- Trade-off matrix grounding the defer decision:

  | Dimension | Main agent + `SessionStart` (recommended) | Optional `flash_lite` relay subagent (deferred) |
  | --- | --- | --- |
  | Startup latency | Single agent turn; drops to 2 MCP calls (`register` + parked `wait_for_message`) once `SessionStart` titles the conversation | Adds subagent spawn + cold MCP initialization + relay handoff turn before the parent is reachable |
  | Inbound message latency | Single hop (broker -> main agent reactive wakeup) | Two hops (broker -> `flash_lite` LLM turn -> `send_message` -> parent wakeup), adding model latency and token cost on every inbound message |
  | Failure modes & fidelity | Exact verbatim broker `rendered` output; `ExitBannerWatcher` cancels the parked waiter on `/exit` | `flash_lite` may paraphrase or drop fields when forwarding, stall or hit context limits over long sessions, or leave orphaned subagent waiters on `/exit` |
  | Session-title parity | `ANTIGRAVITY_CONVERSATION_ID` belongs directly to the user-visible main conversation | Subagent has a separate child `conversationId`, breaking 1:1 parity with the parent conversation title |
  | Cross-harness consistency | Only Antigravity needs a parked `wait_for_message`; Claude and OpenCode already push out-of-band | Antigravity-only complexity with zero benefit for Claude Code, OpenCode, or Codex |

- Revisit criteria: reconsider a relay subagent only if Antigravity CLI introduces a deterministic, zero-LLM background MCP listener primitive or if main-agent parked `wait_for_message` turns measurably degrade long-session context windows after `SessionStart` titling lands.

## Transition

- Record the defer decision and revisit criteria in `skills/agentelegraph/SKILL.md` (keeping Antigravity `listen` mode instructions focused on direct `register` + parked `wait_for_message` without subagent indirection).
- Keep `src/launch/mod.rs` free of subagent-spawning launch prompts so all four harnesses continue sharing the single `/agentelegraph register` contract.
