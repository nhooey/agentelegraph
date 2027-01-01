---
state: proposed
needs:
  - broker-push-channels-and-app-sidecar
  - proxy-plugin-wiring-and-canary
touches:
  - internal/channels/channels.go
  - internal/server/mcp_handler.go
  - internal/launch/exit_banner.go
  - internal/launch/pty_runner.go
  - plugins/antigravity/mcp_config.json
  - internal/workarounds/
  - skills/agentelegraph/SKILL.md
observed-commit: cd83898
---

# Native event-driven push delivery for Antigravity CLI

## Observed state

Antigravity CLI (`agy`) has no documented mechanism to push an asynchronous message into an idle interactive TUI conversation from outside the turn loop:

- `product.v1.ConversationService` documents only `CreateConversation`, `ListConversations`, `GetConversation`, `UpdateConversation`, and `DeleteConversation`, with no `SendMessage` or step-injection RPC.
- Antigravity MCP (`mcp_config.json`) documents `notifications/tools/list_changed` and MCP Apps (`ui://`), with no server-initiated push channel capability equivalent to Claude Code's `claude/channel`.
- Antigravity Sidecars (`sidecar.json` with `agentapi send-message`) are documented only for Antigravity App (desktop): while `agy` 1.6.5 validates plugin `sidecar.json` manifests via `agy plugin validate` and exposes `agentapi send-message` on `PATH` inside agent shells, `agy --help` still does not document CLI sidecar management, so `check-agy-workarounds --check sidecar-agentapi-availability` treats ambient `agentapi` on `PATH` under `agy` CLI as `still-broken` until CLI sidecar management is documented.
- As a result, `agy` CLI `listen` mode parks `wait_for_message(timeout_seconds: -1)` with `background: "always"`, which occupies a background task slot, requires one re-park call per received message cycle, and requires the PTY `ExitBannerWatcher` workaround in `internal/launch/exit_banner.go` and `internal/launch/pty_runner.go` to prevent `/exit` hangs.

## The ideal

Antigravity CLI (`agy`) receives inbound `agentelegraph` messages over true event-driven push—either an upstream Antigravity MCP push-channel notification on `GET /mcp` SSE wired directly into `PushChannelRegistry` or a documented `agy` CLI `ConversationService` / sidecar message-injection API—eliminating parked `wait_for_message(background: "always")` tasks, per-message re-parking tool calls, and the PTY `ExitBannerWatcher` `/exit` hang workaround.

## Done instead

All other workstreams in [Programmatic and low-turn messaging](../_0-overview.md) ship immediately without waiting on upstream Antigravity CLI:

- `SessionStart` and async `PreInvocation` hooks pre-register over HTTP `POST /sessions/register`, sync titles via `ConversationService`, and reduce startup to zero turns (`on-demand` / `send-only`) or one turn (`listen`).
- `agentelegraph mcp-proxy` shields parked `wait_for_message` listeners across broker restarts with zero LLM wakeups and cancels waiters immediately on `stdin` EOF.
- `metadata.user_markdown` eliminates verbatim Markdown echo tokens, and `wait_reply_seconds` collapses synchronous peer queries to one tool call.
- Antigravity App (desktop) users receive an opt-in `sidecar.json` + `agentapi send-message` bridge via [Multi-driver PushChannelRegistry and opt-in Antigravity App sidecar bridge](broker-push-channels-and-app-sidecar.md).

## Desired state

- When upstream Antigravity CLI ships a documented push capability (detected by `check-agy-workarounds --check mcp-push-channel-capability` or `sidecar-agentapi-availability` returning exit code `1`), `PushChannelRegistry` (`internal/channels/channels.go`) and `brokerMCPHandler` (`internal/server/mcp_handler.go`) enable native Antigravity CLI push delivery automatically on `register(mode: "listen")`.
- `plugins/antigravity/mcp_config.json` removes `"background": "always"` from `wait_for_message`, keeping `wait_for_message(timeout_seconds: 0)` solely for explicit inbox drains (matching Claude Code's push architecture).
- `ExitBannerWatcher` (`internal/launch/exit_banner.go`) and its PTY cancel-waiter hook (`internal/launch/pty_runner.go`) are retired once neither parked listeners nor the upstream `agy` `/exit` hang remain active, and the corresponding canary probes in `internal/workarounds/` are retired in the same change.
- `skills/agentelegraph/SKILL.md` updates Antigravity CLI `listen` mode to zero parked background tasks and zero per-message re-parking turns.

## Transition

- Wait for `nix run .#check-agy-workarounds -- --check mcp-push-channel-capability` or `--check sidecar-agentapi-availability` to report `fixed` against an installed `agy` CLI release documenting the upstream push interface.
- Implement the `DriverAntigravityMcpChannel` (or documented CLI push) driver in `internal/channels/channels.go` and advertise its documented capability in `internal/server/mcp_handler.go`.
- Remove `"background": "always"` from `plugins/antigravity/mcp_config.json`, retire `ExitBannerWatcher` / PTY cancel hooks in `internal/launch/exit_banner.go` and `internal/launch/pty_runner.go` (when `exit-hang` is also retired or no parked tool remains), update `skills/agentelegraph/SKILL.md`, and remove the retired canary probe from `internal/workarounds/` in the same change.
- Verify live end-to-end delivery into an idle `agy` CLI session with zero parked `wait_for_message` calls via `nix run .#mux-integration-test`.
