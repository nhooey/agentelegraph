---
state: implemented
needs:
  - atomic-batch-and-wal-hardening
touches:
  - src/cli/broker/send.rs
  - src/cli/args.rs
  - tests/integration/e2e_broker/delivery.rs
observed-commit: d0c971c
---

# CLI send --wait-reply body fallback, --dry-run fix, and filter validation

## Observed state

`format_send_response` (`src/cli/broker/send.rs`) prints an empty reply card whenever `send --wait-reply` returns a `metadata_only` reply (`body: None`, as produced for `codex` and unknown vendors after draining the reply), checks `resp.deliveries` ahead of `resp.dry_run` (making the dry-run branch unreachable and dropping `--thread`), allows `<to_session>` combined with `--filter-*` when `--body`/`--stdin` is passed (silently broadcasting instead of erroring), and omits `value_delimiter = ','` on `SendCommandArgs::exclude_sessions` (`src/cli/args.rs`).

## Desired state

- `format_send_response` renders `resp.dry_run` ahead of `resp.deliveries`, listing `matched_sessions` and preserving `--thread` on dry-run cards.
- When `reply.body` is absent (`metadata_only` response), `send --wait-reply` falls back to `resp.rendered` instead of printing a blank reply after consuming the message.
- `agentelegraph send` rejects combining a positional `<to_session>` with any `--filter-*` flag regardless of whether the body is supplied positionally, via `--body`, or via `--stdin`.
- `SendCommandArgs::exclude_sessions` uses `#[arg(value_delimiter = ',')]` (`clap::Arg::value_delimiter`) consistently with other multi-value selector flags.

### Check

- Live-broker CLI integration tests in `tests/integration/e2e_broker/delivery.rs` exercise `agentelegraph send --wait-reply` for `codex` callers, `send --dry-run --filter-vendor ... --thread ...`, `send --stdin`, `send --exclude-sessions a,b`, `send` under `policy.enforce`, and rejection of `<to_session>` combined with `--filter-*`.
- `cargo test --test integration e2e_broker::delivery` and `src/cli/broker/send.rs` unit tests pass cleanly.

## Transition

1. Reorder `resp.dry_run` ahead of `resp.deliveries` in `format_send_response` (`src/cli/broker/send.rs`), thread `--thread` into dry-run cards, and render `resp.rendered` when `reply.body` is `None`.
2. Enforce mutual exclusion between positional `<to_session>` and `--filter-*` flags across all body input modes in `src/cli/broker/send.rs`, and add `#[arg(value_delimiter = ',')]` to `exclude_sessions` in `src/cli/args.rs`.
3. Add live-broker CLI integration tests for `--wait-reply`, `--dry-run`, `--filter-*`, `--stdin`, `--exclude-sessions`, and `policy.enforce` in `tests/integration/e2e_broker/delivery.rs`.
