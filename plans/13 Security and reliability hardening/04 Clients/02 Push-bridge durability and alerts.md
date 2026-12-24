---
state: implemented
touches:
  - src/cli/daemon/push_bridge/mod.rs
  - src/cli/daemon/push_bridge/tests.rs
observed-commit: d0c971c
---

# Push-bridge durable retry outbox, SIGTERM handling, and alert formatting

## Observed state

`run_single_cycle` in `src/cli/daemon/push_bridge/mod.rs` drains messages via `wait(timeout_seconds: 0)` before calling `runner.send_message(...)` so any `agentapi` error, timeout, or Unix `SIGTERM` (ignored by `ctrl_c()`-only shutdown) permanently drops drained messages, races live listeners between `POST /query` and `wait(0)`, leaks evicted sessions in `mcp_clients`/`ownership_cache` without `DELETE /mcp`, fails to format unread-timeout and ack-timeout synthetic alerts when `rendered` is `None`, passes unguarded positional `agentapi` arguments, duplicates `find_executable_in_path`, and never invokes `MockAgentApiRunner::fail_next` in `tests.rs`.

## Desired state

- `push-bridge` persists drained payloads atomically (`0o600` via `crate::util::fs::write_owner_only_atomic`) to a local per-conversation retry outbox under `state_dir` before invoking `agentapi send-message`, deletes outbox entries only after `agentapi` confirms delivery, and replays pending outbox items on subsequent cycles and restarts.
- Shutdown handles Unix `SIGTERM` via `tokio::signal::unix::signal(SignalKind::terminate())` alongside `SIGINT` (matching `src/cli/daemon/serve.rs`), flushing state and sending `DELETE /mcp` for active bridge sessions before exit.
- Polling re-checks listener liveness before draining so live listeners are not stolen, evicts departed sessions from `mcp_clients` and `ownership_cache` with `DELETE /mcp`, renders both unread-timeout and ack-timeout synthetic alerts via core alert card builders when `rendered` is `None`, guards positional `agentapi` arguments with `--`, and reuses `crate::util::path::find_on_path`.

### Check

- Tests in `src/cli/daemon/push_bridge/tests.rs` exercise `MockAgentApiRunner::fail_next` and simulated restarts to prove failed or interrupted `agentapi` deliveries persist in the outbox and succeed on retry with zero message loss.
- Unit tests cover Unix `SIGTERM` clean shutdown, stale cache eviction with `DELETE /mcp`, unread-timeout and ack-timeout alert formatting with `rendered: None`, and leading-dash `conversation_id` / payload `--` argument safety.

## Transition

1. Replace local `find_executable_in_path` in `src/cli/daemon/push_bridge/mod.rs` with `crate::util::path::find_on_path` and add `--` guards for positional `agentapi` arguments.
2. Add the atomic `0o600` local retry outbox via `crate::util::fs::write_owner_only_atomic` under `state_dir`, wiring `run_single_cycle` to replay pending outbox entries before draining new messages and to delete entries only on `Ok(())` from `runner.send_message(...)`.
3. Wire Unix `tokio::signal::unix::signal(SignalKind::terminate())` into `shutdown`, add listener liveness re-check and stale `mcp_clients`/`ownership_cache` eviction with `DELETE /mcp`, and format both `unread_timeout_alert` and `ack_timeout_alert` payloads when `rendered` is `None`.
4. Expand `src/cli/daemon/push_bridge/tests.rs` to test `MockAgentApiRunner::fail_next`, outbox replay across restart, eviction, alert formatting, and leading-dash arguments.
