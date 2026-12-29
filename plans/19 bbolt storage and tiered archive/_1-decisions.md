# Decisions — bbolt storage and tiered archive

## Reuse and dependency verification

Every non-trivial Go sub-capability was live-verified against official package registries, GitHub releases, licenses, and exported API signatures on `2026-12-29`.

| Sub-capability | Tier | Pinned library / tool (License) | Verified public API entry point |
| --- | --- | --- | --- |
| Embedded ACID key-value active store and compaction | 4 | `go.etcd.io/bbolt` `v1.4.4` (MIT) | `bbolt.Open(path, 0o600, opts)`, `(*bbolt.DB).Update`, `(*bbolt.DB).View`, `(*bbolt.Tx).CreateBucketIfNotExists`, `(*bbolt.Tx).Bucket`, `(*bbolt.Bucket).Cursor`, `bbolt.Compact(dst, src, txMaxSize)`, `(*bbolt.Tx).WriteTo(w io.Writer)` |
| Streaming Zstandard compression for sealed monthly archives | 4 | `github.com/klauspost/compress/zstd` `v1.18.7` (BSD-3-Clause) | `zstd.NewWriter(w, zstd.WithEncoderLevel(...))`, `(*zstd.Encoder).Write`, `(*zstd.Encoder).Close`, `zstd.NewReader(r, zstd.WithDecoderLowmem(true))`, `(*zstd.Decoder).Read`, `(*zstd.Decoder).Close` |
| Active record serialization (recommended default) | 1 | Go standard library `encoding/json` | `json.Marshal`, `json.Unmarshal` over versioned Go persistence DTOs |
| Alternative binary record serialization (evaluated) | 4 | `github.com/fxamacker/cbor/v2` `v2.10` (MIT) / `github.com/vmihailenco/msgpack/v5` `v5.4.1` (BSD-2-Clause) | `cbor.EncOptions{Sort: cbor.SortCoreDeterministic}.EncMode()`, `cbor.Marshal`, `cbor.Unmarshal` / `msgpack.Marshal`, `msgpack.Unmarshal` |
| Retention rule validation and glob matching (recommended default) | 2 / 4 | Existing `github.com/santhosh-tekuri/jsonschema/v6` `v6.0.3` (Apache-2.0) + `github.com/gobwas/glob` `v1.1.0` (MIT) | `(*jsonschema.Schema).Validate`, `glob.Compile(pattern)`, `(*glob.Pattern).Match` |
| Alternative user-defined expression engines (evaluated) | 4 | `github.com/expr-lang/expr` `v1.17.7` (MIT) / `github.com/google/cel-go` `v0.31.0` (Apache-2.0 / BSD-3-Clause) | `expr.Compile(code, expr.Env(env), expr.AsBool())`, `expr.Run(program, env)` / `cel.NewEnv`, `(*cel.Env).Compile`, `(*cel.Env).Program` |
| One-time legacy `broker.sqlite3` (`0001`–`0017`) upgrade reader | 2 / 4 | Existing `modernc.org/sqlite` `v1.64.0` (BSD-3-Clause) confined to `internal/storage/migrate/` | `database/sql.Open("sqlite", "file:...?mode=ro&_pragma=busy_timeout(5000)")`, `(*sql.DB).Query` |
| CloudEvents 1.0 export envelope and UUIDv7 generation | 2 | Existing `internal/eventlog` (`github.com/google/uuid` `v1.6.0`, BSD-3-Clause) | `eventlog.NewBuilder`, `(*eventlog.Builder).Build`, `eventlog.Envelope.MarshalNDJSON`, `eventlog.NewUUIDv7At`, `eventlog.FormatTimestamp` |
| Property-based stateful differential verification | 4 | `pgregory.net/rapid` `v1.3.0` (MPL-2.0) | `rapid.Check`, `rapid.Make`, `rapid.Repeat`, `rapid.StateMachine` |

### Explicit compromise disclosures

- **Thin in-memory `core.BrokerState` write-through cache over `bbolt` rather than secondary SQL indexes:** `bbolt` is a pure B+ tree key-value store with no built-in SQL query planner or multi-column `GROUP BY` engine.
  Because `agentelegraph` already maintains a complete, pure, immutable `internal/core.BrokerState` and pure `internal/core/query` evaluator, keeping the bounded active working set (`<= 64 MiB` / `<= 50,000` messages) in memory synchronized atomically with `bbolt` buckets avoids ~3,800 lines of duplicated SQL translation while keeping every query deterministic and testable in pure Go.
  The trade-off is bounded RAM proportional to the active working set (mitigated directly by `storage.archive`'s size and count watermarks).
- **Companion `YYYY-MM.meta.json` sidecar manifests alongside `YYYY-MM.ndjson.zst` partitions:** Streaming `zstd` frames do not carry domain metadata (`min_created_at`, `max_created_at`, `min_id`, `max_id`, `message_count`, `sessions` bloom/set) in their frame headers.
  Writing a small (~1 KB) atomically renamed `YYYY-MM.meta.json` sidecar per monthly partition enables `O(1)` partition pruning on time-bounded and ID-bounded queries without decompressing unrelated months, while allowing full manifest reconstruction from the `.ndjson.zst` file if a sidecar is ever missing.
- **Confining `modernc.org/sqlite` to `internal/storage/migrate/` during Rust→Go upgrade transition:** Removing `modernc.org/sqlite` completely on Day 1 would strand users with existing Rust `v0.4.0` `broker.sqlite3` files.
  Confining the read-only importer to `internal/storage/migrate/` eliminates ~3,800 lines of runtime SQLite store code from the daemon immediately while keeping a clean seam to delete the importer later (or gate it behind `-tags nomigrate` for minimal containers).

## Active store engine: `go.etcd.io/bbolt` over runtime `modernc.org/sqlite`

- **Decision:** Replace Go's runtime `internal/storage/sqlite/` store (~3,800 non-test lines) with `internal/storage/bbolt/` backed by `go.etcd.io/bbolt` (`v1.4.4`, MIT) paired with pure `core.BrokerState` as the authoritative active-set store.
- **Drivers:** Eliminates the massive SQL translation layer that duplicated pure `internal/core/query` logic in hand-written SQL, drops `modernc.org/sqlite`'s C-transpiled SQLite runtime from the hot daemon path, gives single-file ACID B+ tree durability with `0o600` permissions, and exposes `bbolt.Compact` and `(*bbolt.Tx).WriteTo` natively in pure Go (`CGO_ENABLED=0`).

### Alternatives Considered

- **Keep `modernc.org/sqlite` as the permanent Go runtime store:** Preserves direct SQL `EXPLAIN QUERY PLAN` filtering without keeping the active set in RAM, but forces maintaining ~3,800 lines of parallel SQL logic alongside pure `internal/core/`, suffers C-to-Go transpilation overhead, and still requires a separate archival/vacuum strategy for unbounded history.
- **Use `dgraph-io/badger` or `cockroachdb/pebble` (LSM-tree KV stores):** Optimized for high-throughput write-heavy multi-gigabyte workloads, but introduce multi-file SST/WAL directories, background compaction goroutines, and heavier memory footprints unnecessary for a single-machine local agent broker with a `<= 64 MiB` active set.
- **Use embedded NATS JetStream KV (`nats.KeyValue`) for local active state:** Already evaluated and rejected in Plan `18` because JetStream KV is designed for replicated streams rather than single-transaction multi-bucket atomic updates (`sessions` + `messages` + `mcp_sessions` + sequence counters).

## Active store record codec: JSON vs. CBOR or msgpack

- **Status:** Open (blocks `active-bbolt-store-and-sqlite-migration-goal`).
- **Recommended default:** Deterministic stdlib `encoding/json` inside a versioned persistence wrapper (`format_version: 1` stored in the `meta` bucket).
- **Drivers:** Zero additional third-party dependencies, deterministic key ordering for Go structs and sorted maps, instant human inspectability for debugging/recovery (`bbolt` dump tools), and negligible encode/decode overhead at broker message rates (sub-millisecond per mutation; full reload of 50,000 messages takes `< 150 ms`).

### Alternatives Considered

- **Canonical CBOR (`github.com/fxamacker/cbor/v2` `v2.10`, MIT):** Compact binary encoding with RFC 8949 Core Deterministic Encoding and ~25–35% smaller values than JSON, but adds a third-party binary codec and makes raw `bbolt` inspection opaque without a decoder; worthwhile only if active-set reloads or disk size become a measured bottleneck.
- **MessagePack (`github.com/vmihailenco/msgpack/v5` `v5.4.1`, BSD-2-Clause):** Fast binary codec, but lacks RFC-standardized deterministic map encoding by default and adds another dependency for marginal space savings once older terminal messages move to `zstd`-compressed archives.

## Retention policy rules: declarative rule list vs. expression engine

- **Status:** Open (blocks `retention-policy-and-archive-engine-goal`).
- **Recommended default:** Pure declarative `storage.archive` thresholds (`min_age`, `max_age`, `max_active_bytes`, `max_active_messages`, `target_ratio`, `mode: "any" | "all"`) plus an optional ordered `rules:` list (`[{when_age, when_size_bytes, when_count, match_session, match_thread}]`) validated strictly at config load against `config/go-extensions.schema.yaml` using existing `santhosh-tekuri/jsonschema/v6` (`v6.0.3`) and `gobwas/glob` (`v1.1.0`).
- **Drivers:** Zero new dependencies, guaranteed linear-time non-Turing-complete evaluation, zero risk of expression DoS or runtime type errors, instant fail-fast validation on daemon startup, and full expressiveness for every practical agent-broker policy (global age/size/count watermarks plus per-session or per-thread retention overrides).

### Alternatives Considered

- **Optional `github.com/expr-lang/expr` (`v1.17.7`, MIT) predicate field (`rule_expr`):** Compact Go-native expression compiler (`expr.Compile` + `expr.AsBool()` + compile node budgets, with `v1.17.7` recursion fixes) that allows arbitrary boolean formulas like `(age_hours >= 72 && active_bytes > 33554432) || thread_id == "noisy-ci"`.
  Viable as an optional opt-in field if users need boolean algebra beyond `mode: "any" | "all"` and `rules:`, at the cost of one extra MIT dependency and a documented expression environment contract.
- **Optional `github.com/google/cel-go` (`v0.31.0`, Apache-2.0 / BSD-3-Clause) predicate field:** Non-Turing-complete by specification with strong static type checking (`cel.NewEnv` / `Compile`), but pulls in `google.golang.org/protobuf`, `antlr4`, and `google.golang.org/genproto`, noticeably inflating binary size and build closure for a lightweight local broker.

## Archive on-disk format: zstd NDJSON vs. read-only bbolt partitions

- **Status:** Open (blocks `retention-policy-and-archive-engine-goal`).
- **Recommended default:** Sealed monthly `zstd`-compressed canonical NDJSON partitions (`archive/YYYY-MM.ndjson.zst` via `github.com/klauspost/compress/zstd` `v1.18.7`) paired with a companion `archive/YYYY-MM.meta.json` summary manifest, stored with `0o700` directory and `0o600` file permissions.
- **Drivers:** Achieves 5–10x compression on agent text payloads (far smaller than uncompressed B+ tree pages), streams directly into `agentelegraph archive export` and external audit pipelines with zero format translation, supports `O(1)` time-range and ID-range partition pruning via `YYYY-MM.meta.json`, and keeps every archived record self-describing with original UUIDv7 `id` and RFC 3339ns UTC `time`.

### Alternatives Considered

- **Sealed read-only `bbolt` monthly partitions (`archive/YYYY-MM.bbolt`):** Reuses the `bbolt` engine with `O(log N)` point lookups by `MessageId` (`GET /messages/{id}`) without decompressing a month file, and supports zero-copy mmap reads.
  Rejected as default because `bbolt` does not compress values (5–10x larger on disk), requires opening multiple mmap file descriptors across months, and still requires a full export serializer to emit CloudEvents 1.0 / JSONL for external audit ingestion; conversely, monthly `zstd` NDJSON partitions for a local broker decompress in a few milliseconds when pruned to 1–2 matching months.

## Legacy `broker.sqlite3` upgrade boundary

- **Decision:** Provide `agentelegraph migrate-sqlite [--from <path>] [--to <path>]` plus an opt-in automatic first-boot upgrade when `broker.bbolt` does not exist and `broker.sqlite3` is present, confining `modernc.org/sqlite` (`v1.64.0`) strictly to `internal/storage/migrate/`.
- **Drivers:** Guarantees seamless one-shot upgrades from Rust `v0.4.0` `broker.sqlite3` (`0001`–`0017`) databases without retaining ~3,800 lines of runtime SQLite query code in the Go daemon, and preserves the original `broker.sqlite3` file untouched as a rollback safety net.

### Alternatives Considered

- **Maintain both `SqliteStore` and `BboltStore` at runtime behind a config toggle:** Doubles storage maintenance, CI matrix, and differential test surface permanently with no user benefit once `bbolt` achieves full parity.
- **Drop SQLite migration completely and require starting with an empty database:** Loses registered sessions, `session_secret` tokens, unread messages, and conversation history on upgrade from Rust `v0.4.0`.

## Archived message immutability and graceful file deletion

- **Decision:** Treat archived messages as strictly terminal and immutable: `wait` (`DrainUnread` / `DrainMatchingReply`) reads only the active `bbolt` store; `revoke` and `ack` against an archived `MessageId` return clean typed domain errors (`ErrCodeArchivedReadOnly` / `ErrCodeMessageNotRevocable`); and deleting archive files from disk (via `agentelegraph archive purge` or manual `rm`) produces zero daemon errors, degrading read queries cleanly to remaining partitions plus the active `bbolt` store.
- **Drivers:** Preserves strict append-only immutability for archived records so exported audit history never drifts, and lets operators safely ingest archived partitions into an external audit database and purge local archive files without restarting or breaking the running broker.

### Alternatives Considered

- **Allow `ack` mutations to rewrite sealed archive partitions in place:** Breaks archive immutability, complicates crash safety, and invalidates already-exported audit snapshots; prevented structurally by the retention invariant that never archives messages with active unacknowledged `require_ack` leases.
- **Fail queries with an I/O error if an expected archive partition is missing on disk:** Breaks the primary audit-handoff workflow where operators purge exported archive files to reclaim local disk space.
