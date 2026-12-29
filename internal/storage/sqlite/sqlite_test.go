package sqlite

import (
	"database/sql"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/storagetest"
)

func TestSqliteStoreContractInMemory(t *testing.T) {
	storagetest.RunBrokerStoreContract(t, func(t *testing.T) storage.BrokerStore {
		t.Helper()
		store, err := OpenInMemory()
		if err != nil {
			t.Fatalf("OpenInMemory: %v", err)
		}
		t.Cleanup(func() { _ = store.Close() })
		return store
	})
}

func TestSqliteStoreContractFileBacked(t *testing.T) {
	storagetest.RunBrokerStoreContract(t, func(t *testing.T) storage.BrokerStore {
		t.Helper()
		dbPath := filepath.Join(t.TempDir(), "nested", "broker.sqlite3")
		store, err := Open(dbPath, 5_000, config.SqliteSynchronousFull)
		if err != nil {
			t.Fatalf("Open(%s): %v", dbPath, err)
		}
		t.Cleanup(func() { _ = store.Close() })
		return store
	})
}

func TestSqliteStorePermissionsAndPragmas(t *testing.T) {
	dbPath := filepath.Join(t.TempDir(), "nested", "broker.sqlite3")
	store, err := Open(dbPath, 5_000, config.SqliteSynchronousFull)
	if err != nil {
		t.Fatalf("Open full: %v", err)
	}
	defer func() { _ = store.Close() }()

	var journalMode string
	if err := store.DB().QueryRow("PRAGMA journal_mode").Scan(&journalMode); err != nil {
		t.Fatalf("PRAGMA journal_mode: %v", err)
	}
	if !strings.EqualFold(journalMode, "wal") {
		t.Fatalf("expected WAL journal_mode, got %q", journalMode)
	}

	var syncMode int64
	if err := store.DB().QueryRow("PRAGMA synchronous").Scan(&syncMode); err != nil {
		t.Fatalf("PRAGMA synchronous: %v", err)
	}
	if syncMode != 2 {
		t.Fatalf("expected PRAGMA synchronous = 2 (FULL), got %d", syncMode)
	}

	var userVersion int64
	if err := store.DB().QueryRow("PRAGMA user_version").Scan(&userVersion); err != nil {
		t.Fatalf("PRAGMA user_version: %v", err)
	}
	if userVersion != LatestSchemaVersion {
		t.Fatalf("expected PRAGMA user_version = %d, got %d", LatestSchemaVersion, userVersion)
	}

	if runtime.GOOS != "windows" {
		dirInfo, err := os.Stat(filepath.Dir(dbPath))
		if err != nil {
			t.Fatalf("stat parent dir: %v", err)
		}
		if got := dirInfo.Mode().Perm(); got != 0o700 {
			t.Fatalf("expected 0700 parent dir, got %#o", got)
		}
		dbInfo, err := os.Stat(dbPath)
		if err != nil {
			t.Fatalf("stat db file: %v", err)
		}
		if got := dbInfo.Mode().Perm(); got != 0o600 {
			t.Fatalf("expected 0600 db file, got %#o", got)
		}
	}

	normalStore, err := OpenInMemoryWithSynchronous(config.SqliteSynchronousNormal)
	if err != nil {
		t.Fatalf("OpenInMemoryWithSynchronous normal: %v", err)
	}
	defer func() { _ = normalStore.Close() }()
	var normalSync int64
	if err := normalStore.DB().QueryRow("PRAGMA synchronous").Scan(&normalSync); err != nil {
		t.Fatalf("PRAGMA synchronous normal: %v", err)
	}
	if normalSync != 1 {
		t.Fatalf("expected PRAGMA synchronous = 1 (NORMAL), got %d", normalSync)
	}
}

func TestSqliteUpgradeCompatibilityV16AndV17RustLayout(t *testing.T) {
	migrations, err := loadEmbeddedMigrations()
	if err != nil {
		t.Fatalf("loadEmbeddedMigrations: %v", err)
	}
	if len(migrations) != 17 {
		t.Fatalf("expected 17 embedded migrations, got %d", len(migrations))
	}

	// 1. Build a populated Rust-style v16 database (schema_migrations 1..=16, PRAGMA user_version = 0).
	v16Path := filepath.Join(t.TempDir(), "rust_v16.sqlite3")
	rawV16, err := sql.Open(sqliteDriverName, v16Path)
	if err != nil {
		t.Fatalf("open raw v16: %v", err)
	}
	if _, err := rawV16.Exec(`CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL);`); err != nil {
		t.Fatalf("create schema_migrations: %v", err)
	}
	for _, m := range migrations[:16] {
		if _, err := rawV16.Exec(m.sql); err != nil {
			t.Fatalf("apply v%d: %v", m.version, err)
		}
		if _, err := rawV16.Exec("INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?, 1000)", m.version); err != nil {
			t.Fatalf("record v%d: %v", m.version, err)
		}
	}
	if _, err := rawV16.Exec(`INSERT INTO sessions (
		session_id, vendor, workspace, description, conversation_id, metadata_json,
		supports_claude_channel, mode, registered_at_ms, last_seen_at_ms, exited_at_ms,
		session_secret, session_epoch
	) VALUES ('alpha', 'claude-code', '/repo/app', 'lead', 'conv-16', '{"team":"core"}', 1, 'listen', 1000, 2000, NULL, 'sec-alpha', 3)`); err != nil {
		t.Fatalf("insert v16 session: %v", err)
	}
	if _, err := rawV16.Exec(`INSERT INTO messages (
		id, from_session, to_session, thread_id, idempotency_key, body, metadata_json,
		delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms, ack_state,
		require_ack, delivery_attempts, unread_surfaced_at_ms
	) VALUES (42, 'alpha', 'alpha', 'thr-16', 'idem-16', 'from v16', '{"k":"v"}', 'pending', 2500, NULL, NULL, 'unacked', 0, 0, 2600)`); err != nil {
		t.Fatalf("insert v16 message: %v", err)
	}
	if _, err := rawV16.Exec(`INSERT INTO mcp_sessions (
		mcp_session_id, initialize_params_json, bound_session_id, session_epoch, updated_at_ms
	) VALUES ('mcp-v16', '{"protocolVersion":"2025-03-26"}', 'alpha', 3, 2700)`); err != nil {
		t.Fatalf("insert v16 mcp_session: %v", err)
	}
	_ = rawV16.Close()

	// Open with Go SqliteStore -> upgrades v16 -> v17, preserves all rows and sqlite_sequence >= 42.
	upgradedV16, err := Open(v16Path, 5_000, config.SqliteSynchronousFull)
	if err != nil {
		t.Fatalf("Open v16 upgrade: %v", err)
	}
	defer func() { _ = upgradedV16.Close() }()

	alphaID, _ := core.ParseSessionId("alpha")
	sess, err := upgradedV16.GetSession(alphaID)
	if err != nil || sess == nil || sess.SessionEpoch != 3 || sess.ConversationID == nil || *sess.ConversationID != "conv-16" {
		t.Fatalf("v16 session mismatch after upgrade: %+v err=%v", sess, err)
	}
	msgID42, _ := core.NewMessageId(42)
	msg42, err := upgradedV16.GetMessage(alphaID, msgID42)
	if err != nil || msg42.Body != "from v16" || msg42.UnreadSurfacedAt == nil || msg42.UnreadSurfacedAt.Int64() != 2600 {
		t.Fatalf("v16 message mismatch after upgrade: %+v err=%v", msg42, err)
	}
	mcpV16, err := upgradedV16.LoadMcpSession("mcp-v16")
	if err != nil || mcpV16 == nil || mcpV16.BoundSessionID == nil || *mcpV16.BoundSessionID != alphaID || mcpV16.SessionEpoch != 3 {
		t.Fatalf("v16 mcp_session mismatch after upgrade: %+v err=%v", mcpV16, err)
	}
	// Verify sqlite_sequence preserved across v17 table rebuild (next message id > 42).
	tNow, _ := core.NewTimestampMs(3_000)
	nextMsg, err := upgradedV16.SendMessage(core.SendMessageInput{
		FromSession: alphaID,
		ToSession:   alphaID,
		Body:        "after v17 rebuild",
		Now:         tNow,
	})
	if err != nil || nextMsg.Message.ID.Int64() <= 42 {
		t.Fatalf("expected sqlite_sequence preserved (>42), got id=%v err=%v", nextMsg.Message.ID, err)
	}

	// 2. Build a populated Rust-style v17 database (schema_migrations 1..=17, PRAGMA user_version = 0)
	// including origin_node, origin_message_id, and envelope_id columns.
	v17Path := filepath.Join(t.TempDir(), "rust_v17.sqlite3")
	rawV17, err := sql.Open(sqliteDriverName, v17Path)
	if err != nil {
		t.Fatalf("open raw v17: %v", err)
	}
	if _, err := rawV17.Exec(`CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL);`); err != nil {
		t.Fatalf("create schema_migrations v17: %v", err)
	}
	for _, m := range migrations {
		if _, err := rawV17.Exec(m.sql); err != nil {
			t.Fatalf("apply v%d: %v", m.version, err)
		}
		if _, err := rawV17.Exec("INSERT INTO schema_migrations (version, applied_at_ms) VALUES (?, 1000)", m.version); err != nil {
			t.Fatalf("record v%d: %v", m.version, err)
		}
	}
	envUUID := "0194f000-0000-7000-8000-000000000001"
	if _, err := rawV17.Exec(`INSERT INTO sessions (
		session_id, vendor, workspace, description, conversation_id, metadata_json,
		supports_claude_channel, mode, registered_at_ms, last_seen_at_ms, exited_at_ms,
		session_secret, session_epoch
	) VALUES ('beta', 'codex', '/repo/app', NULL, NULL, '{}', 0, 'on-demand', 1000, 2000, NULL, 'sec-beta', 5)`); err != nil {
		t.Fatalf("insert v17 session: %v", err)
	}
	if _, err := rawV17.Exec(`INSERT INTO messages (
		id, from_session, to_session, thread_id, body, metadata_json,
		delivery_state, created_at_ms, ack_state, require_ack, delivery_attempts,
		origin_node, origin_message_id, envelope_id
	) VALUES (7, 'remote@node-b', 'beta', 'fed-thr', 'federated v17', '{}', 'pending', 2500, 'unacked', 0, 0, 'node-b', 99, ?)`, envUUID); err != nil {
		t.Fatalf("insert v17 message: %v", err)
	}
	_ = rawV17.Close()

	openedV17, err := Open(v17Path, 5_000, config.SqliteSynchronousFull)
	if err != nil {
		t.Fatalf("Open v17: %v", err)
	}
	defer func() { _ = openedV17.Close() }()

	betaID, _ := core.ParseSessionId("beta")
	msgID7, _ := core.NewMessageId(7)
	msg7, err := openedV17.GetMessage(betaID, msgID7)
	if err != nil {
		t.Fatalf("GetMessage v17: %v", err)
	}
	if msg7.OriginNode == nil || msg7.OriginNode.String() != "node-b" ||
		msg7.OriginMessageID == nil || msg7.OriginMessageID.Int64() != 99 ||
		msg7.EnvelopeID == nil || msg7.EnvelopeID.String() != envUUID {
		t.Fatalf("v17 federated columns mismatch: %+v", msg7)
	}
}

func TestSqliteRejectsSchemaVersionTooNewFailClosed(t *testing.T) {
	// 1. PRAGMA user_version = 18
	p1 := filepath.Join(t.TempDir(), "future_pragma.sqlite3")
	raw1, err := sql.Open(sqliteDriverName, p1)
	if err != nil {
		t.Fatalf("open raw1: %v", err)
	}
	if _, err := raw1.Exec("PRAGMA user_version = 18"); err != nil {
		t.Fatalf("set user_version: %v", err)
	}
	_ = raw1.Close()

	if _, err := Open(p1, 5_000, config.SqliteSynchronousFull); !storage.IsStorageErrorKind(err, storage.ErrKindSchemaVersionTooNew) {
		t.Fatalf("expected ErrKindSchemaVersionTooNew for PRAGMA user_version=18, got %v", err)
	}

	// 2. schema_migrations version = 18 (with PRAGMA user_version = 0)
	p2 := filepath.Join(t.TempDir(), "future_table.sqlite3")
	raw2, err := sql.Open(sqliteDriverName, p2)
	if err != nil {
		t.Fatalf("open raw2: %v", err)
	}
	if _, err := raw2.Exec(`CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at_ms INTEGER NOT NULL);
		INSERT INTO schema_migrations (version, applied_at_ms) VALUES (18, 1000);`); err != nil {
		t.Fatalf("seed future schema_migrations: %v", err)
	}
	_ = raw2.Close()

	if _, err := Open(p2, 5_000, config.SqliteSynchronousFull); !storage.IsStorageErrorKind(err, storage.ErrKindSchemaVersionTooNew) {
		t.Fatalf("expected ErrKindSchemaVersionTooNew for schema_migrations=18, got %v", err)
	}
}

func explainPlan(t *testing.T, db *sql.DB, sqlText string, args ...any) string {
	t.Helper()
	rows, err := db.Query("EXPLAIN QUERY PLAN "+sqlText, args...)
	if err != nil {
		t.Fatalf("EXPLAIN QUERY PLAN failed for %q: %v", sqlText, err)
	}
	defer func() { _ = rows.Close() }()
	var lines []string
	for rows.Next() {
		var id, parent, notused int
		var detail string
		if err := rows.Scan(&id, &parent, &notused, &detail); err != nil {
			t.Fatalf("scan EXPLAIN row: %v", err)
		}
		lines = append(lines, detail)
	}
	return strings.Join(lines, "\n")
}

func TestSqliteExplainQueryPlanUsesPartialAndCompositeIndexes(t *testing.T) {
	store, err := OpenInMemory()
	if err != nil {
		t.Fatalf("OpenInMemory: %v", err)
	}
	defer func() { _ = store.Close() }()

	alice, _ := core.ParseSessionId("alice")
	now, _ := core.NewTimestampMs(10_000)
	awReq := query.CallerAwarenessRequest{
		SessionID:         alice,
		Now:               now,
		SessionTTLSeconds: 3600,
		MinAgeSeconds:     5,
		MaxItems:          10,
		Order:             query.CallerAwarenessOldestFirst,
	}
	outCountSQL, outCountArgs := buildOutboundCountQuery(awReq, core.DeliveryStatePending)
	outRowsSQL, outRowsArgs := buildOutboundRowsQuery(awReq, core.DeliveryStatePending)

	cases := []struct {
		name          string
		sql           string
		args          []any
		expectedIndex string
	}{
		{
			name:          "due_unread_alerts",
			sql:           sqlSelectDueUnreadAlerts,
			args:          []any{int64(10_000), int64(50)},
			expectedIndex: "idx_messages_due_unread_alerts",
		},
		{
			name:          "due_ack_expiry_alerts",
			sql:           sqlSelectDueAckExpiryAlerts,
			args:          []any{int64(10_000), int64(50)},
			expectedIndex: "idx_messages_due_ack_expiry_alerts",
		},
		{
			name:          "requeue_expired_pre_start_leases",
			sql:           sqlRequeueExpiredPreStartLeases,
			args:          []any{"alice", int64(10_000), int64(3)},
			expectedIndex: "idx_messages_ack_lease_expiry",
		},
		{
			name:          "has_pending_unread_resolutions",
			sql:           sqlHasPendingUnreadResolutions,
			args:          []any{"alice"},
			expectedIndex: "idx_messages_pending_unread_resolutions",
		},
		{
			name:          "select_pending_unread_resolutions",
			sql:           sqlSelectPendingUnreadResolutions,
			args:          []any{"alice"},
			expectedIndex: "idx_messages_pending_unread_resolutions",
		},
		{
			name:          "drain_matching_reply_pending",
			sql:           sqlDrainMatchingReplyPending,
			args:          []any{"alice", "bob", int64(1_000), nil, nil},
			expectedIndex: "idx_messages_target_state_id",
		},
		{
			name:          "select_by_idempotency",
			sql:           sqlSelectMessageByIdempotency,
			args:          []any{"alice", "key-1"},
			expectedIndex: "idx_messages_sender_idempotency",
		},
		{
			name:          "select_by_origin_envelope",
			sql:           sqlSelectMessageByOriginEnvelope,
			args:          []any{"node-a", "0194f000-0000-7000-8000-000000000001"},
			expectedIndex: "idx_messages_origin_envelope",
		},
		{
			name:          "awareness_pending_inbound_count",
			sql:           sqlPendingInboundCount,
			args:          []any{"alice"},
			expectedIndex: "idx_messages_state_to_created",
		},
		{
			name:          "awareness_pending_outbound_count",
			sql:           outCountSQL,
			args:          outCountArgs,
			expectedIndex: "idx_messages_state_from_created",
		},
		{
			name:          "awareness_pending_outbound_rows",
			sql:           outRowsSQL,
			args:          outRowsArgs,
			expectedIndex: "idx_messages_state_from_created",
		},
		{
			name:          "history_caller_recent",
			sql:           sqlListHistoryCallerRecent,
			args:          []any{"alice", nil, int64(50)},
			expectedIndex: "idx_messages_from_id",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			plan := explainPlan(t, store.DB(), tc.sql, tc.args...)
			if !strings.Contains(plan, tc.expectedIndex) {
				t.Fatalf("expected EXPLAIN QUERY PLAN for %s to use %s, got:\n%s", tc.name, tc.expectedIndex, plan)
			}
			if strings.Contains(plan, "SCAN messages") {
				t.Fatalf("EXPLAIN QUERY PLAN for %s must not full-scan messages:\n%s", tc.name, plan)
			}
		})
	}
}
