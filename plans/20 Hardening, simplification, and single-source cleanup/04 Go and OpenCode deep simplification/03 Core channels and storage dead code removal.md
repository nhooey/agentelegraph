---
state: implemented
needs:
  - core-broker-display-and-tailnet-hardening
  - federation-security-and-nats-outbox-reliability
  - archive-locking-crash-safety-and-tiered-query-hot-path
  - logging-archive-cli-display-overrides-and-unified-mux
touches:
  - docs/development.md
  - internal/core/events.go
  - internal/core/errors.go
  - internal/core/state.go
  - internal/core/state_test.go
  - internal/core/ids.go
  - internal/core/display/alert.go
  - internal/core/display/card.go
  - internal/core/display/table.go
  - internal/core/query/activity.go
  - internal/core/query/eval.go
  - internal/core/query/types.go
  - internal/core/query/query_test.go
  - internal/channels/channels.go
  - internal/channels/channels_test.go
  - internal/broker/broker_test.go
  - internal/broker/clock.go
  - internal/broker/errors.go
  - internal/broker/query.go
  - internal/broker/send.go
  - internal/cli/archive_subcmd_test.go
  - internal/protocol/http.go
  - internal/storage/store.go
  - internal/storage/memory.go
  - internal/storage/bbolt/store.go
  - internal/storage/bbolt/sessions.go
  - internal/storage/bbolt/messages.go
  - internal/storage/tiered/reader.go
  - internal/storage/tiered/tiered.go
  - internal/eventlog/envelope.go
  - internal/eventlog/sinks_test.go
  - internal/eventlog/file_sink_test.go
  - internal/eventlog/stdout_sink_test.go
  - internal/eventlog/nats_sink_test.go
  - internal/eventlog/fanout_dispatcher_test.go
  - internal/eventlog/replay_canary_test.go
observed-commit: d4dd0e8
---

# Core channels and storage dead code removal

## Observed state

Across `internal/`, dead code from prior migrations and speculative abstractions remains wired into interfaces and tests: `core.DomainEvent` (plus discarded `[]DomainEvent` returns on 8 `BrokerState` methods), `BboltStore.ImportState`, `ClaimDueUnreadAlerts`, `ClaimDueAckExpiryAlerts`, retired SQLite `ErrCode*` constants in `internal/core/errors.go`, `HeaderFederationNodeID`, test-only `AntigravityMcpChannel`/`LocalEventBridge` push drivers, test-only `EvaluateActivitySnapshot`, duplicate UUIDv7 (`eventlog/envelope.go`) and `ValidateMessageBodyScope` (`broker/query.go` vs `core/query/eval.go`) helpers, zero-caller exported helpers inside those packages, and a 1,000-LOC `internal/eventlog/sinks_test.go`.

## Desired state

- `internal/core/events.go` is absent and the 8 `BrokerState` mutation methods return only their live result values without discarded `[]DomainEvent` slices.
- `BboltStore.ImportState`, `BrokerStore.ClaimDueUnreadAlerts`, `BrokerStore.ClaimDueAckExpiryAlerts`, retired SQLite `ErrCode*` constants in `internal/core/errors.go`, `HeaderFederationNodeID`, test-only `AntigravityMcpChannel` and `LocalEventBridge` drivers, `EvaluateActivitySnapshot`, and zero-caller exported helpers inside `internal/core/`, `internal/channels/`, `internal/broker/`, `internal/protocol/`, `internal/storage/`, and `internal/eventlog/` are absent, with `broker_test.go` using `ClaudeMcpChannel`.
- `internal/eventlog/envelope.go` reuses `core`'s canonical UUIDv7 generator, `internal/broker/query.go` reuses `query.ValidateMessageBodyScope` from `internal/core/query/eval.go`, and `internal/eventlog/sinks_test.go` is split into focused per-sink test files under 400 LOC each.

### Check

- `go test -race ./...` and `golangci-lint run --config .golangci.yml ./...` pass with zero unused-symbol warnings or test regressions.
- `git grep` confirms zero remaining references to `DomainEvent`, `ImportState`, `ClaimDueUnreadAlerts`, `ClaimDueAckExpiryAlerts`, `HeaderFederationNodeID`, `AntigravityMcpChannel`, `LocalEventBridge`, and `EvaluateActivitySnapshot`.

## Transition

1. Delete `internal/core/events.go` and update all 8 `BrokerState` mutation callers across `internal/storage/memory.go`, `internal/storage/bbolt/sessions.go`, `internal/storage/bbolt/messages.go`, `internal/storage/bbolt/store.go`, and `internal/core/state_test.go`.
2. Delete `ImportState`, `ClaimDueUnreadAlerts`, `ClaimDueAckExpiryAlerts`, retired SQLite `ErrCode*` in `internal/core/errors.go`, `HeaderFederationNodeID`, `EvaluateActivitySnapshot`, and zero-caller exported helpers strictly within the declared packages.
3. Delete `AntigravityMcpChannel` and `LocalEventBridge` from `internal/channels/channels.go`, updating `channels_test.go` and `broker_test.go` to test real `ClaudeMcpChannel` dispatch.
4. Route `internal/eventlog/envelope.go` through `core`'s UUIDv7 generator, route `internal/broker/query.go` through `query.ValidateMessageBodyScope`, and split `internal/eventlog/sinks_test.go` by sink.
