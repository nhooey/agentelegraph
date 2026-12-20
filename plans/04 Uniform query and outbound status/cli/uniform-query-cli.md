---
state: implemented
needs:
  - http-query-endpoint
touches:
  - src/cli/mod.rs
  - src/cli/broker/mod.rs
  - src/cli/broker/query.rs
  - src/cli/broker/activity.rs
  - src/cli/broker/messages.rs
  - src/cli/broker/sessions.rs
  - nix/harness-permissions.nix
  - docs/cli-and-mcp.md
---

# Uniform CLI query subcommand and ergonomic aliases

## Observed state

`src/cli/mod.rs` exposes `agentelegraph sessions` (with visible alias `list`) backed by `src/cli/broker/sessions.rs`, which calls `GET /sessions` and prints a fixed five-column session table (`SESSION`, `VENDOR`, `UNREAD`, `WORKSPACE`, `DESCRIPTION`) or raw JSON.
There is no unified CLI query subcommand spanning sessions, messages, unread outbound queues, threads, time intervals, recipient liveness, and grouped summaries.

## Desired state

- `src/cli/mod.rs` exposes `agentelegraph query [sessions|messages|threads|summary]` (defaulting to `sessions` when omitted) plus ergonomic top-level shortcuts backed by the exact same `POST /query` request, with zero legacy `sessions` or `list` subcommands:
  - `agentelegraph messages`: shorthand for `agentelegraph query messages` (preserving CLI compatibility with existing `agentelegraph messages` flags documented in `docs/multi-bot-workflows.md`).
  - `agentelegraph unread`: shorthand for `agentelegraph query messages --state pending`.
  - `agentelegraph activity`: shorthand projecting the live conversation and waiting-request view over `POST /query`.
- `src/cli/broker/query.rs` exposes typed flags mapping directly onto `Query`: `--from`, `--to`, `--thread`, `--session`, `--vendor`, `--workspace`, `--mode`, `--state`, `--status`, `--min-age`, `--max-age`, `--created-after`, `--created-before`, `--last-seen-within`, `--group-by`, `--sort`, `--limit`, `--no-body`, and `--json`.
- Terminal output renders clean, aligned tables tailored to each `QueryView` (`sessions` with live `STATUS` and `MODE`, `messages` with `ID`, `STATE`, `FROM`, `TO`, `THREAD`, `AGE`, and `STATUS`, `threads`, and `summary` buckets), while `--json` prints pretty-formatted `QueryResponse` JSON.
- `src/cli/broker/sessions.rs` does not exist; `src/cli/broker/query.rs` owns all CLI query subcommands.

## Transition

- Create `src/cli/broker/query.rs` translating CLI flags into `Query`, calling `BrokerClient::query`, and formatting aligned terminal tables or JSON output for all four views.
- Replace `Command::Sessions` with `Command::Query`, `Command::Messages`, and `Command::Unread`, routing `Command::Activity` over `POST /query` in `src/cli/mod.rs` and `src/cli/broker/mod.rs`, and remove `src/cli/broker/sessions.rs`.
- Add CLI argument-parsing and table-rendering unit tests covering all views, filter flags, `--json` output, and empty-result messages.
