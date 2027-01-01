---
state: implemented
touches:
  - internal/pushbridge/
  - internal/cli/push_bridge_cmd.go
  - internal/cli/cli_launch_bridge_test.go
observed-commit: d4dd0e8
---

# Push bridge HTTP wait simplification

## Observed state

`internal/cli/push_bridge_cmd.go` spans 942 lines inside `internal/cli/`, implements a custom stateful Streamable HTTP MCP JSON-RPC + SSE client just to wait for inbound messages, swallows outbox persistence errors, and grows `ownershipCache` without eviction.

## Desired state

- Push-bridge orchestration lives in a dedicated `internal/pushbridge/` package behind a thin Cobra CLI entrypoint in `internal/cli/push_bridge_cmd.go`.
- `internal/pushbridge/` polls and blocks on inbound messages using stateless `POST /messages/wait` via `internal/client.BrokerClient` (per [Replace custom MCP clients in push-bridge and OpenCode with HTTP wait](../_1-decisions.md#replace-custom-mcp-clients-in-push-bridge-and-opencode-with-http-wait)), eliminating the bespoke MCP session and SSE client.
- Outbox persistence failures are logged and surfaced rather than silently dropped (preventing silent message loss), and `ownershipCache` evicts stale or excess entries on a bounded TTL/capacity policy.

### Check

- `go test -race ./internal/pushbridge/... ./internal/cli/...` passes tests verifying stateless `POST /messages/wait` delivery, graceful `broker_restarting` retry, outbox write-error propagation without dropping unpersisted deliveries, and bounded `ownershipCache` eviction.

## Transition

1. Extract push-bridge runtime types, outbox queue, and `agentapi` runner from `internal/cli/push_bridge_cmd.go` into `internal/pushbridge/`.
2. Replace the custom MCP initialize/wait/DELETE client with `BrokerClient.WaitForMessage` against `POST /messages/wait`.
3. Propagate outbox persist errors before marking messages handled and add TTL/size eviction to `ownershipCache`.
4. Leave `internal/cli/push_bridge_cmd.go` as a thin flag/config wiring wrapper, remove the blank `var _` keeper in `internal/cli/cli_launch_bridge_test.go`, and expand tests in `internal/pushbridge/` and `internal/cli/cli_launch_bridge_test.go`.
