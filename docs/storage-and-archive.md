# Storage and tiered archive

`agentelegraph` persists active broker state in an embedded `bbolt` key-value database (`broker.bbolt`) and seals aged terminal messages into compressed monthly archive partitions under `storage.archive.dir`.
Active reads and writes stay fast and bounded in size while historical queries and downstream exports remain available without external database services.

## Active `bbolt` store

The daemon stores live sessions, session secrets, active messages, idempotency keys, and persisted MCP sessions in a single `bbolt` file configured by `storage.bbolt_path` (default `~/.local/share/agentelegraph/broker.bbolt`).

- **Filesystem permissions:** Parent directories are created with mode `0700` and the database file is created and maintained with mode `0600` so session secrets and message bodies stay owner-readable only.
- **Crash durability:** Every state transition commits atomically inside a single `bbolt` read-write transaction with shadow-page copy-on-write semantics and `fsync`, so abrupt `SIGKILL` crashes recover cleanly without WAL sidecar files.
- **Compaction (`Compact`):** `bbolt` reuses freed pages internally rather than shrinking the file automatically, so post-archive sweeps and `agentelegraph archive run --compact` compact the database into a fresh `0600` file and atomically replace it when reclaimable space meets `storage.archive.compact_min_reclaim_ratio`.
- **Consistent snapshots (`WriteSnapshot`):** `BboltStore.WriteSnapshot` streams a point-in-time read-only copy of the active database without blocking concurrent readers or corrupting in-flight writes.

## One-time SQLite migration

Existing deployments upgrading from a legacy `broker.sqlite3` database can convert state into `broker.bbolt` either explicitly with `agentelegraph migrate-sqlite` or automatically at daemon startup via `storage.auto_migrate_sqlite`.

### CLI migration (`migrate-sqlite`)

Run `agentelegraph migrate-sqlite` while the broker daemon is stopped to extract sessions, session secrets, messages, federated metadata, MCP sessions, and the message ID sequence from `broker.sqlite3` into `broker.bbolt`:

```bash
agentelegraph migrate-sqlite \
  --from ~/.local/share/agentelegraph/broker.sqlite3 \
  --to ~/.local/share/agentelegraph/broker.bbolt
```

- **Read-only source:** The migrator opens `broker.sqlite3` read-only and leaves the original file untouched as a rollback backup.
- **Atomic verified write:** All records are written to a `0600` temporary file, verified for full parity by reopening the temporary `bbolt` store, fsynced, and atomically renamed into `--to`.
- **Overwrite guard:** Migration refuses to overwrite an existing destination file unless `--force` is explicitly passed.

### Opt-in startup auto-migration

Setting `storage.auto_migrate_sqlite: true` runs a guarded one-shot migration at daemon startup only when `storage.bbolt_path` does not yet exist and the configured `storage.db_path` (`broker.sqlite3`) is present:

```yaml
storage:
  bbolt_path: "~/.local/share/agentelegraph/broker.bbolt"
  auto_migrate_sqlite: true
```

Once `broker.bbolt` exists, subsequent restarts skip auto-migration automatically and leave `broker.sqlite3` untouched.

## Archive retention policy

When `storage.archive.enabled` is `true`, a background sweeper runs every `storage.archive.sweep_interval` and executes a strict two-phase archival cycle: it first seals and fsyncs eligible terminal messages into monthly gzip-compressed JSONL partitions (`YYYY-MM.jsonl.gz`) with sidecar JSON manifests (`YYYY-MM.manifest.json`), and only then deletes those sealed message IDs from `broker.bbolt`.
Live or in-flight messages (such as `pending`, `queued_for_peer`, or unacknowledged `require_ack` messages) and messages younger than `storage.archive.min_age` are never archived.

### Configuration defaults

| Option | Purpose | Default |
| --- | --- | --- |
| `storage.bbolt_path` | Path to the active `bbolt` database file. | `~/.local/share/agentelegraph/broker.bbolt` |
| `storage.auto_migrate_sqlite` | Run one-shot SQLite migration on startup when `broker.bbolt` is absent. | `false` |
| `storage.archive.enabled` | Master toggle for background archival sweeps. | `true` |
| `storage.archive.dir` | Directory holding monthly `.jsonl.gz` partitions and `.manifest.json` sidecars. | `~/.local/share/agentelegraph/archive` |
| `storage.archive.include_in_queries` | Include archived partitions in `POST /query` and `GET /messages/{id}` by default. | `true` |
| `storage.archive.min_age` | Minimum age safety floor before any terminal message is eligible for archival. | `"24h"` |
| `storage.archive.max_age` | Age threshold triggering time-based archival (supports `d` day suffix). | `"30d"` |
| `storage.archive.max_active_bytes` | Active `broker.bbolt` file size watermark in bytes (`0` disables). | `67108864` |
| `storage.archive.max_active_messages` | Active message count watermark (`0` disables). | `50000` |
| `storage.archive.target_ratio` | Fraction of active watermarks to drain down to during a sweep (`0 < r < 1`). | `0.8` |
| `storage.archive.mode` | Trigger combination mode: `any` (age or watermark pressure) or `all` (both required). | `"any"` |
| `storage.archive.sweep_interval` | Positive interval between background archive sweeps. | `"1h"` |
| `storage.archive.compact_after_archive` | Compact `broker.bbolt` after deleting archived messages when reclaim threshold is met. | `true` |
| `storage.archive.compact_min_reclaim_ratio` | Minimum fraction of active size reclaimed before triggering compaction (`0..=1`). | `0.25` |
| `storage.archive.rules` | Optional ordered list of scoped retention rules evaluated top-to-bottom. | `[]` |

### Trigger modes and declarative rules

- **`mode: "any"` vs `mode: "all"`:** Under `any`, terminal messages older than `max_age` are archived immediately and watermark pressure (`max_active_bytes` or `max_active_messages`) archives oldest eligible messages down to `target_ratio`; under `all`, archival runs only when both age and watermark conditions are satisfied.
- **Declarative `rules`:** Each entry in `storage.archive.rules` may scope archival by `match_session` (glob against `from_session` or `to_session`) and `match_thread` (glob against `thread_id`), with per-rule `when_age`, `when_count`, and `when_size_bytes` overrides while still respecting the global `min_age` safety floor.

```yaml
storage:
  archive:
    enabled: true
    min_age: "24h"
    max_age: "30d"
    max_active_bytes: 67108864
    max_active_messages: 50000
    target_ratio: 0.8
    mode: "any"
    sweep_interval: "1h"
    compact_after_archive: true
    compact_min_reclaim_ratio: 0.25
    rules:
      - match_session: "ci-*"
        match_thread: "build-*"
        when_age: "7d"
```

### Nix module options

Home Manager, `nix-darwin`, and NixOS modules expose validated camelCase options under `services.agentelegraph.storage` and `services.agentelegraph.storage.archive` that serialize to snake_case in `--system-config` only when configured:

```nix
services.agentelegraph.storage = {
  bboltPath = "/var/lib/agentelegraph/broker.bbolt";
  autoMigrateSqlite = true;
  archive = {
    enabled = true;
    dir = "/var/lib/agentelegraph/archive";
    includeInQueries = true;
    minAge = "24h";
    maxAge = "30d";
    maxActiveBytes = 67108864;
    maxActiveMessages = 50000;
    targetRatio = 0.8;
    mode = "any";
    sweepInterval = "1h";
    compactAfterArchive = true;
    compactMinReclaimRatio = 0.25;
    rules = [
      {
        matchSession = "ci-*";
        whenAge = "7d";
      }
    ];
  };
};
```

Runtime paths (`bboltPath` and `archive.dir`) are validated at Nix evaluation time to reside outside `/nix/store`.

## Transparent archive querying and immutability

The daemon wraps `BboltStore` and a manifest-pruned `ArchiveReader` behind `TieredStore`, so historical queries span both active and sealed messages seamlessly while skipping monthly partitions whose manifest bounds do not intersect the query window.

- **REST and MCP queries:** `POST /query` accepts an optional `include_archive` boolean and `GET /messages/{id}` accepts `?include_archive=true|false`, defaulting to `storage.archive.include_in_queries`.
- **CLI query flags:** Query commands accept `--include-archive` to force scanning sealed partitions and `--no-archive` to restrict reads to active `broker.bbolt` state.
- **Immutable sealed records:** Once a terminal message is sealed into an archive partition, it is strictly read-only; mutations such as `revoke` or `ack` reject archived messages rather than rewriting sealed partitions.

## Archive CLI workflows

`agentelegraph archive` provides four downstream-agnostic subcommands for inspecting, sweeping, exporting, and pruning sealed monthly partitions without coupling the broker to any specific external store.

### Inspecting storage (`archive status`)

Report active `broker.bbolt` size, live versus terminal message counts, and per-month partition statistics (pass `--json` for machine-readable output):

```bash
agentelegraph archive status
agentelegraph archive status --json
```

### Triggering an on-demand sweep (`archive run`)

Evaluate the configured retention policy immediately, preview with `--dry-run`, or force post-sweep compaction with `--compact`:

```bash
agentelegraph archive run --dry-run
agentelegraph archive run --compact
```

### Exporting sealed records (`archive export`)

Stream sealed archive records to `stdout` (or atomically to a `0600` file via `--out`) in either CloudEvents 1.0 NDJSON (`--format cloudevents`, default) or canonical JSONL (`--format jsonl`), optionally bounded by `--after` and `--before` (RFC 3339 or Unix milliseconds):

```bash
agentelegraph archive export \
  --format cloudevents \
  --after 2026-01-01T00:00:00Z \
  --out /var/backups/agentelegraph-2026-q1.ndjson
```

- **Body redaction by default:** Exports redact raw message bodies and acknowledgment notes by default (`--redact-body`), emitting `body_bytes` and `body_sha256` metadata instead.
- **Opt-in body export:** Pass `--include-body` only when transferring archive data to a trusted destination (`--include-body` and `--redact-body` are mutually exclusive).

### Purging old partitions (`archive purge`)

Delete sealed monthly partitions after downstream backup or retention expiry using `--yes` confirmation together with either `--before <timestamp>` or `--all`:

```bash
agentelegraph archive purge --before 2026-01-01T00:00:00Z --yes
agentelegraph archive purge --all --yes
```

- **Whole-partition safety:** `--before` deletes only monthly partitions whose `max_created_at_ms` is less than or equal to the cutoff timestamp, skipping partially overlapping months rather than rewriting or truncating them.
- **Graceful degradation:** Missing, empty, or purged archive directories never block active broker reads or writes; `TieredStore` serves live state from `broker.bbolt` and skips absent partitions cleanly.
