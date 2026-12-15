---
state: implemented
touches:
  - src/bin/check_agy_workarounds/cli.rs
  - src/bin/check_agy_workarounds/mock_server.rs
  - src/bin/check_agy_workarounds/probes.rs
  - src/bin/check_agy_workarounds/report.rs
  - src/bin/check_agy_workarounds/runtime.rs
observed-commit: dfa6202
---

# Antigravity hook and push-delivery capability canaries

## Observed state

`src/bin/check_agy_workarounds/` implements four probes (`exit-hang`, `turn1-mcp-race`, `hook-conversation-service-env`, and `pre-tool-use-updated-input`), and `runtime.rs` emits `"updatedInput"` instead of Antigravity's documented `"overwrite"` key when probing `PreToolUse` argument mutation.
No probe currently verifies whether the installed Antigravity environment supports `PreInvocation` `terminationBehavior: "terminate"` paired with `systemMessage.metadata.user_markdown` (patched upstream in `agy` `1.5.29`), whether `agy` advertises any MCP push-channel client capability or wakes an idle conversation on server-initiated `GET /mcp` SSE notifications, or whether Antigravity Sidecars (`sidecar.json` / `agentapi send-message`) are available in the installed host runtime.

## Desired state

- **Accurate three-state capability and retirement canaries in `src/bin/check_agy_workarounds/`:**
  - Every probe adheres strictly to the three-state exit contract (`0` `still-broken` / unsupported, `1` `fixed` / capability available with exact files and symbols to adopt or retire, `2` `inconclusive` on missing binary, OAuth, or network errors), runs against throwaway temp workspaces without mutating user config, and prints the detected `agy` version.
  - **`pre-tool-use-overwrite`:** replaces `pre-tool-use-updated-input` by emitting Antigravity's documented `"overwrite"` object in `mutate-input.sh` and verifying whether bare `agy` delivers the overwritten arguments to the local mock MCP server.
  - **`pre-invocation-terminate-user-markdown`:** tests a `PreInvocation` hook returning both `"terminationBehavior": "terminate"` and `injectSteps` with `systemMessage: { systemMessage: "", metadata: { user_markdown: "..." } }`, confirming clean turn termination without backend protobuf scrubbing panics (`0` panics / fails open, `1` terminates cleanly and renders inline, `2` inconclusive).
  - **`mcp-push-channel-capability`:** inspects the `initialize` `capabilities` object sent by bare `agy` to the local mock Streamable HTTP MCP server and emits a test server-initiated notification on `GET /mcp` SSE while the session is idle, reporting `1` (`fixed` / available) if upstream Antigravity advertises a push-channel capability or wakes the idle conversation on notification receipt, else `0` (`still-broken` / unsupported).
  - **`sidecar-agentapi-availability`:** checks whether the installed Antigravity surface exposes documented Sidecar management (`sidecar.json`) and `agentapi send-message` support in a throwaway check (distinguishing Antigravity App from `agy` CLI without probing any undocumented RPCs).
- **Offline dry-run and unit coverage:**
  - `check-agy-workarounds --dry-run` enumerates every probe with its retirement or adoption surface and exits `0` offline inside `nix flake check` (`nix/checks/shell.nix`).

## Transition

- Replace `PreToolUseUpdatedInput` with `PreToolUseOverwrite` using `"overwrite"` in `src/bin/check_agy_workarounds/cli.rs`, `probes.rs`, `runtime.rs`, and `report.rs`.
- Add `PreInvocationTerminateUserMarkdown`, `McpPushChannelCapability`, and `SidecarAgentapiAvailability` variants to `CheckSelection` and `ProbeKind` in `src/bin/check_agy_workarounds/cli.rs` with pure classification functions and mock-server capture hooks in `mock_server.rs`, `probes.rs`, `runtime.rs`, and `report.rs`.
- Add deterministic unit tests for every probe's classification matrix (`still-broken`, `fixed`, `inconclusive`) and update `nix/checks/shell.nix` if `--dry-run` assertions verify probe listings.
