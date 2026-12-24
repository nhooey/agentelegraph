---
state: implemented
touches:
  - plugins/opencode/agentelegraph.ts
  - plugins/opencode/agentelegraph.test.ts
observed-commit: d0c971c
---

# OpenCode zero-echo delivery, disk secret persistence, and parity

## Observed state

`plugins/opencode/agentelegraph.ts` filters out `WaitMessageItem::metadata_only` payloads (`body: None`) under `display.programmatic_render: never` so every inbound message is drained and silently dropped, references nonexistent `rendered_plain`, swallows `client.session.promptAsync` errors after draining, stores secrets only in memory (lost on `opencode --continue`), leaks cached `session_secret` onto explicit cross-session tool calls, races Turn 1 against `inFlightPreRegistrations`, lets default session titles override `AGENTELEGRAPH_LAUNCH_NAME`, drifts on `AGENTELEGRAPH__*` env/IPv6/URL/mux/mode handling, omits `DELETE /mcp` and command timeouts, renames the active `tmux` window instead of `$TMUX_PANE` without `--`, and never renders broker synthetic alerts or `caller_awareness`.

## Desired state

- `extractWaitEnvelope` and `isInboundMessage` accept `metadata_only` inbound messages whenever `envelope.rendered` is present, render toasts from `envelope.rendered` without referencing `rendered_plain`, and log or surface `client.session.promptAsync` failures instead of discarding drained deliveries.
- OpenCode persists session credentials atomically (`0o600` via `node:fs` `writeFileSync` + `chmodSync` + `renameSync`) under `$XDG_STATE_HOME/agentelegraph/opencode/<session_id>.json`, caches `envelope.session_secret` from `wait` responses, awaits `inFlightPreRegistrations` in `tool.execute.before`, preserves cached `mode` on `register`, and injects cached `session_secret` across all six tools only when the caller omits or matches the cached `session_id`.
- Launch and environment resolution prioritizes `AGENTELEGRAPH_LAUNCH_NAME` over auto-generated `"New session - ..."` titles, aligns with Rust `AGENTELEGRAPH__*` env vars, IPv6 bracket formatting, and `new URL(...).origin` custom paths, attaches `cmux_pane`/`cmux_workspace`/`tmux_pane` metadata, passes `tmux rename-window -t <TMUX_PANE> --` and `cmux ... --` bounded by `AbortSignal.timeout(500)`, and sends `DELETE /mcp` on listener stop or reconnect.
- Inbound rendering displays both unread-timeout and ack-timeout synthetic broker alerts and `caller_awareness` summaries consistently with the Rust broker skill contract.

### Check

- `bun test plugins/opencode/agentelegraph.test.ts` passes regressions covering `echo_rendered: true` / `metadata_only` delivery, `promptAsync` error surfacing, `--continue` disk persistence (`0o600`), cross-session secret non-leakage, `inFlightPreRegistrations` serialization, `AGENTELEGRAPH_LAUNCH_NAME` precedence, `AGENTELEGRAPH__*` / IPv6 / custom-path URL parsing, `tmux -t` / `--` args, `DELETE /mcp` teardown, and alert / `caller_awareness` rendering.
- `nix flake check` passes all OpenCode plugin and formatting checks.

## Transition

1. Fix `isInboundMessage`, `extractWaitEnvelope`, `renderInboundForToast`, and `startListener` error handling in `plugins/opencode/agentelegraph.ts` to eliminate silent message drops under `display.programmatic_render: never` and remove `rendered_plain`.
2. Add atomic `0o600` disk state persistence under `$XDG_STATE_HOME/agentelegraph/opencode/`, cache `session_secret` from `wait`, await `inFlightPreRegistrations`, and centralize exact-`session_id`-guarded credential and mux metadata injection across all six tools.
3. Align env/URL parsing, `AGENTELEGRAPH_LAUNCH_NAME` title precedence, cached `mode` preservation, 500 ms `AbortSignal.timeout`-bounded `tmux -t <TMUX_PANE> --` / `cmux --` execution, `DELETE /mcp` teardown, and synthetic alert plus `caller_awareness` rendering.
4. Expand `plugins/opencode/agentelegraph.test.ts` to cover every failure mode and parity invariant above.
