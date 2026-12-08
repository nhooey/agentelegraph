---
state: proposed
needs:
  - http-query-endpoint
touches:
  - src/cli/mod.rs
  - src/cli/query.rs
  - src/cli/sessions.rs
observed-commit: 3f9764e
---

# Uniform CLI query subcommand and ergonomic aliases

## Observed state

`src/cli/mod.rs` exposes `agentelegraph sessions` (with visible alias `list`) backed by `src/cli/sessions.rs`, which calls `GET /sessions` and prints a fixed five-column session table (`SESSION`, `VENDOR`, `UNREAD`, `WORKSPACE`, `DESCRIPTION`) or raw JSON.
There is no CLI command to inspect messages, unread outbound queues, threads, time intervals, recipient liveness, or grouped summaries.

## Desired state

- **Breaking CLI consolidation:** `src/cli/mod.rs` replaces `agentelegraph sessions` (and `list`) with `agentelegraph query [sessions|messages|threads|summary]` (defaulting to `sessions` when omitted) plus ergonomic top-level shortcuts backed by the exact same `POST /query` request:
  - `agentelegraph messages`: shorthand for `agentelegraph query messages`.
  - `agentelegraph unread`: shorthand for `agentelegraph query messages --state pending`.
- `src/cli/query.rs` exposes typed flags mapping directly onto `Query`: `--from`, `--to`, `--thread`, `--session`, `--vendor`, `--workspace`, `--mode`, `--state`, `--status`, `--min-age`, `--max-age`, `--created-after`, `--created-before`, `--last-seen-within`, `--group-by`, `--sort`, `--limit`, `--no-body`, and `--json`.
- Terminal output renders clean, aligned tables tailored to each `QueryView` (`sessions` with live `STATUS` and `MODE`, `messages` with `ID`, `STATE`, `FROM`, `TO`, `THREAD`, `AGE`, and `STATUS`, `threads`, and `summary` buckets), while `--json` prints pretty-formatted `QueryResponse` JSON.
- `src/cli/sessions.rs` is deleted once superseded by `src/cli/query.rs`.

## Transition

- Create `src/cli/query.rs` translating CLI flags into `Query`, calling `BrokerClient::query`, and formatting aligned terminal tables or JSON output for all four views.
- Replace `Command::Sessions` with `Command::Query`, `Command::Messages`, and `Command::Unread` in `src/cli/mod.rs` and remove `src/cli/sessions.rs`.
- Add CLI argument-parsing and table-rendering unit tests covering all views, filter flags, `--json` output, and empty-result messages.
