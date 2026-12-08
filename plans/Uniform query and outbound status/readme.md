# Uniform query and outbound status

This plan redesigns `agentelegraph` read, filtering, targeting, and command-feedback surfaces from first principles into two unified primitives: a single typed `Query` model across CLI, HTTP, MCP, and storage, and a uniform `CommandEnvelope` carrying piggybacked live caller awareness on every broker command.

## Domain boundaries

- **Query:** pure-`std` typed `Query` ADT (`sessions`, `messages`, `threads`, and `summary` views), unified `SessionSelector` reused by both queries and `send` targeting, `CommandEnvelope<T>` and `CallerAwareness` domain models, display footer rendering, and shipped configuration defaults.
- **Storage:** composite SQLite indexes in `migrations/0005_query_indexes.sql` guaranteeing sub-millisecond indexed reads with zero full-table scans, non-destructive peek semantics, and a single `query` plus `caller_awareness` storage boundary aligned with [Storage plugins](../Storage%20plugins/readme.md).
- **Broker:** unified `BrokerService::query` joining in-process `WakeupHub` and `ChannelRegistry` liveness onto sessions and messages, `send` targeting consolidation, and automatic piggybacked `CallerAwareness` attachment on every authenticated command complementing [Unread timeout alerts](../Unread%20timeout%20alerts/readme.md).
- **Protocol:** breaking consolidation of the MCP tool catalog to five compact flat Draft 2020-12 tools (`register`, `query`, `send`, `revoke`, `wait`) within the Antigravity CLI token budget, plus replacement of `GET /sessions` with `POST /query` in HTTP and `BrokerClient`.
- **CLI:** replacement of `agentelegraph sessions` and `list` with `agentelegraph query` (plus `messages` and `unread` aliases) supporting full typed filters, aggregations, JSON output, and aligned terminal tables.
- **Migration:** breaking-refactor rollout across Antigravity, Claude Code, and OpenCode plugins, Rust hooks, `skills/agentelegraph/SKILL.md`, `README.md`, and E2E/benchmark tests.

```mermaid
flowchart LR
  query["Query (ADT, envelope, config)"]
  storage["Storage (indexes and store boundary)"]
  broker["Broker (query join and piggyback)"]
  protocol["Protocol (MCP catalog and POST /query)"]
  cli["CLI (agentelegraph query)"]
  migration["Migration (plugins, hooks, docs, tests)"]

  query --> storage
  storage --> broker
  broker --> protocol
  protocol --> cli
  protocol --> migration
  cli --> migration
```
