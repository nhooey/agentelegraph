package migrate

import (
	"crypto/sha256"
	"database/sql"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"testing"

	agentelegraph "github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

func mustSessionID(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func mustSecret(t *testing.T, raw string) core.SessionSecret {
	t.Helper()
	s, err := core.ParseSessionSecret(raw)
	if err != nil {
		t.Fatalf("ParseSessionSecret(%q): %v", raw, err)
	}
	return s
}

func mustVendor(t *testing.T, raw string) core.ClientVendor {
	t.Helper()
	v, err := core.ParseClientVendor(raw)
	if err != nil {
		t.Fatalf("ParseClientVendor(%q): %v", raw, err)
	}
	return v
}

func mustTS(t *testing.T, ms int64) core.TimestampMs {
	t.Helper()
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", ms, err)
	}
	return ts
}

func mustIdemKey(t *testing.T, raw string) *core.IdempotencyKey {
	t.Helper()
	k, err := core.ParseIdempotencyKey(raw)
	if err != nil {
		t.Fatalf("ParseIdempotencyKey(%q): %v", raw, err)
	}
	return &k
}

func mustNodeID(t *testing.T, raw string) core.NodeId {
	t.Helper()
	n, err := core.ParseNodeId(raw)
	if err != nil {
		t.Fatalf("ParseNodeId(%q): %v", raw, err)
	}
	return n
}

func mustEnvelopeID(t *testing.T, ms int64, counter uint64) core.EnvelopeId {
	t.Helper()
	e, err := core.EnvelopeIdFromTimestampAndCounter(mustTS(t, ms), counter)
	if err != nil {
		t.Fatalf("EnvelopeIdFromTimestampAndCounter: %v", err)
	}
	return e
}

func strPtr(s string) *string { return &s }

func u64Ptr(v uint64) *uint64 { return &v }

func boolPtr(v bool) *bool { return &v }

func fileSHA256(t *testing.T, path string) [32]byte {
	t.Helper()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read %s for sha256: %v", path, err)
	}
	return sha256.Sum256(data)
}

type fixtureInfo struct {
	srcPath        string
	refStore       *storage.InMemoryStore
	alice          core.SessionId
	bob            core.SessionId
	carol          core.SessionId
	aliceSecret    core.SessionSecret
	bobSecret      core.SessionSecret
	carolSecret    core.SessionSecret
	fedOriginNode  core.NodeId
	fedInboundEnv  core.EnvelopeId
	fedOutboundEnv core.EnvelopeId
	now            core.TimestampMs
	expectedNextID int64
}

func buildPopulatedSqliteFixture(t *testing.T, dir string) fixtureInfo {
	t.Helper()

	srcPath := filepath.Join(dir, "broker.sqlite3")
	store := storage.NewInMemoryStore()

	alice := mustSessionID(t, "alice-session")
	bob := mustSessionID(t, "bob-session")
	carol := mustSessionID(t, "carol-exited")
	aliceSecret := mustSecret(t, "alice-secret-token-123456")
	bobSecret := mustSecret(t, "bob-secret-token-654321")
	carolSecret := mustSecret(t, "carol-secret-token-999999")

	t0 := mustTS(t, 1_700_000_000_000)
	t1 := mustTS(t, 1_700_000_001_000)
	t2 := mustTS(t, 1_700_000_002_000)
	t3 := mustTS(t, 1_700_000_003_000)
	t4 := mustTS(t, 1_700_000_004_000)

	regAlice, err := store.Register(core.RegisterInput{
		SessionID:             alice,
		Vendor:                mustVendor(t, "claude"),
		Workspace:             "/workspace/alpha",
		Description:           strPtr("Alice primary"),
		ConversationID:        strPtr("conv-alice-1"),
		Metadata:              map[string]string{"role": "lead", "team": "core"},
		SupportsClaudeChannel: true,
		Mode:                  core.RegisterModeListen,
		GeneratedSecret:       aliceSecret,
		Now:                   t0,
	})
	if err != nil {
		t.Fatalf("Register alice: %v", err)
	}
	regBob, err := store.Register(core.RegisterInput{
		SessionID:       bob,
		Vendor:          mustVendor(t, "codex"),
		Workspace:       "/workspace/beta",
		Description:     strPtr("Bob worker"),
		Metadata:        map[string]string{"role": "worker"},
		Mode:            core.RegisterModeOnDemand,
		GeneratedSecret: bobSecret,
		Now:             t0,
	})
	if err != nil {
		t.Fatalf("Register bob: %v", err)
	}
	if _, err := store.Register(core.RegisterInput{
		SessionID:       carol,
		Vendor:          mustVendor(t, "opencode"),
		Workspace:       "/workspace/gamma",
		Mode:            core.RegisterModeSendOnly,
		GeneratedSecret: carolSecret,
		Now:             t0,
	}); err != nil {
		t.Fatalf("Register carol: %v", err)
	}
	if _, err := store.MarkSessionExited(carol, t1); err != nil {
		t.Fatalf("MarkSessionExited carol: %v", err)
	}

	// 1. Pending message with unread alert + surfaced tracking + idempotency key.
	unreadAlertAt := mustTS(t, 1_700_000_060_000)
	msgPending, err := store.SendMessage(core.SendMessageInput{
		FromSession:    alice,
		ToSession:      bob,
		ThreadID:       strPtr("thread-alpha"),
		IdempotencyKey: mustIdemKey(t, "idem-pending-1"),
		Body:           "pending body with metadata",
		Metadata:       map[string]string{"priority": "high"},
		UnreadAlertAt:  &unreadAlertAt,
		Now:            t1,
	})
	if err != nil {
		t.Fatalf("SendMessage pending: %v", err)
	}
	if _, err := store.MarkOutboundUnreadSurfaced(alice, []core.MessageId{msgPending.Message.ID}, t2); err != nil {
		t.Fatalf("MarkOutboundUnreadSurfaced: %v", err)
	}

	// 2. Delivered message with require_ack lease + started ack.
	msgAck, err := store.SendMessage(core.SendMessageInput{
		FromSession:       bob,
		ToSession:         alice,
		ThreadID:          strPtr("thread-ack"),
		Body:              "please acknowledge this task",
		RequireAck:        true,
		AckTimeoutSeconds: u64Ptr(120),
		Now:               t1,
	})
	if err != nil {
		t.Fatalf("SendMessage ack: %v", err)
	}
	if _, err := store.DrainUnread(alice, t2, core.RedeliveryPolicy{}); err != nil {
		t.Fatalf("DrainUnread alice: %v", err)
	}
	ackRes, err := store.AckMessage(core.AckMessageInput{
		CallerSession: alice,
		MessageID:     msgAck.Message.ID,
		Status:        core.AckStatusStarted,
		Note:          strPtr("working on it"),
		Now:           t3,
	})
	if err != nil {
		t.Fatalf("AckMessage: %v", err)
	}

	// 3. Revoked message.
	msgRevoke, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		ThreadID:    strPtr("thread-revoked"),
		Body:        "retract this message",
		Now:         t1,
	})
	if err != nil {
		t.Fatalf("SendMessage revoke: %v", err)
	}
	if _, err := store.RevokeMessage(alice, msgRevoke.Message.ID, t2); err != nil {
		t.Fatalf("RevokeMessage: %v", err)
	}

	// 4. Federated outbound mirror (queued_for_peer).
	originNode := mustNodeID(t, "node-east")
	outboundEnv := mustEnvelopeID(t, 1_700_000_002_500, 1)
	if _, err := store.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:        originNode,
		EnvelopeID:        outboundEnv,
		FromSession:       alice,
		ToSession:         mustSessionID(t, "remote-peer"),
		ThreadID:          strPtr("fed-out"),
		Body:              "queued outbound federated payload",
		Metadata:          map[string]string{"hop": "relay-1"},
		RequireAck:        true,
		AckTimeoutSeconds: u64Ptr(90),
		Now:               t2,
	}); err != nil {
		t.Fatalf("RecordFederatedOutbound: %v", err)
	}

	// 5. Federated inbound mirror with origin_message_id + delivery receipt + ack.
	inboundEnv := mustEnvelopeID(t, 1_700_000_003_500, 2)
	remoteOriginMsgID, err := core.NewMessageId(42)
	if err != nil {
		t.Fatalf("NewMessageId: %v", err)
	}
	if _, err := store.IngestFederatedMessage(storage.IngestFederatedMessageInput{
		OriginNode:        originNode,
		OriginMessageID:   &remoteOriginMsgID,
		EnvelopeID:        inboundEnv,
		FromSession:       mustSessionID(t, "remote-sender"),
		ToSession:         bob,
		ThreadID:          strPtr("fed-in"),
		Body:              "inbound federated payload",
		RequireAck:        true,
		AckTimeoutSeconds: u64Ptr(60),
		Now:               t3,
	}); err != nil {
		t.Fatalf("IngestFederatedMessage: %v", err)
	}
	fedInReceipt, err := store.ApplyFederatedDeliveryReceipt(storage.ApplyFederatedDeliveryReceiptInput{
		OriginNode:  originNode,
		EnvelopeID:  inboundEnv,
		DeliveredAt: t4,
	})
	if err != nil {
		t.Fatalf("ApplyFederatedDeliveryReceipt: %v", err)
	}

	// 6. MCP sessions (bound + detached).
	if err := store.SaveMcpSession(storage.StoredMcpSession{
		McpSessionID:         "mcp-alice-1",
		InitializeParamsJSON: `{"protocolVersion":"2025-03-26","clientInfo":{"name":"claude"}}`,
		BoundSessionID:       &alice,
		SessionEpoch:         regAlice.Session.SessionEpoch,
		UpdatedAtMs:          t3,
	}); err != nil {
		t.Fatalf("SaveMcpSession alice: %v", err)
	}
	if err := store.SaveMcpSession(storage.StoredMcpSession{
		McpSessionID:         "mcp-detached-1",
		InitializeParamsJSON: `{"protocolVersion":"2025-03-26","clientInfo":{"name":"probe"}}`,
		BoundSessionID:       nil,
		SessionEpoch:         core.DefaultSessionEpoch,
		UpdatedAtMs:          t2,
	}); err != nil {
		t.Fatalf("SaveMcpSession detached: %v", err)
	}

	// Advance sqlite_sequence ahead of max(id) to verify monotonic next_message_id preservation
	// even when higher message IDs were previously pruned.
	const bumpedSeq int64 = 25

	// Mirror the exact InMemoryStore state into a schema-v17 SQLite fixture database.
	if err := SeedLegacySqliteDB(srcPath, func(db *sql.DB) error {
		if _, err := db.Exec(`
			INSERT INTO sessions (
				session_id, vendor, workspace, description, conversation_id, metadata_json,
				supports_claude_channel, mode, registered_at_ms, last_seen_at_ms, exited_at_ms,
				session_epoch, session_secret
			) VALUES
				(?, 'claude', '/workspace/alpha', 'Alice primary', 'conv-alice-1', '{"role":"lead","team":"core"}', 1, 'listen', ?, ?, NULL, ?, ?),
				(?, 'codex', '/workspace/beta', 'Bob worker', NULL, '{"role":"worker"}', 0, 'on-demand', ?, ?, NULL, ?, ?),
				(?, 'opencode', '/workspace/gamma', NULL, NULL, '{}', 0, 'send-only', ?, ?, ?, 1, ?)
		`,
			alice.String(), t0.Int64(), t3.Int64(), regAlice.Session.SessionEpoch, regAlice.SessionSecret.Expose(),
			bob.String(), t0.Int64(), t1.Int64(), regBob.Session.SessionEpoch, regBob.SessionSecret.Expose(),
			carol.String(), t0.Int64(), t1.Int64(), t1.Int64(), carolSecret.Expose(),
		); err != nil {
			return err
		}

		var ackDeadlineMs any
		if ackRes.AckDeadlineAtMs != nil {
			ackDeadlineMs = ackRes.AckDeadlineAtMs.Int64()
		}
		var fedInDeadlineMs any
		if fedInReceipt.Message.AckDeadlineAtMs != nil {
			fedInDeadlineMs = fedInReceipt.Message.AckDeadlineAtMs.Int64()
		}
		if _, err := db.Exec(`
			INSERT INTO messages (
				id, from_session, to_session, thread_id, idempotency_key, body, metadata_json,
				delivery_state, created_at_ms, delivered_at_ms, revoked_at_ms,
				ack_state, ack_updated_at_ms, ack_note, require_ack, ack_timeout_seconds, ack_deadline_at_ms,
				delivery_attempts, unread_alert_at_ms, unread_alert_sent_at_ms, ack_expiry_alert_sent_at_ms,
				unread_surfaced_at_ms, unread_resolved_notified_at_ms,
				origin_node, origin_message_id, envelope_id
			) VALUES
				(1, ?, ?, 'thread-alpha', 'idem-pending-1', 'pending body with metadata', '{"priority":"high"}',
				 'pending', ?, NULL, NULL,
				 'unacked', NULL, NULL, 0, NULL, NULL,
				 0, ?, NULL, NULL, ?, NULL,
				 NULL, NULL, NULL),
				(2, ?, ?, 'thread-ack', NULL, 'please acknowledge this task', '{}',
				 'delivered', ?, ?, NULL,
				 'started', ?, 'working on it', 1, 120, ?,
				 1, NULL, NULL, NULL, NULL, NULL,
				 NULL, NULL, NULL),
				(3, ?, ?, 'thread-revoked', NULL, 'retract this message', '{}',
				 'revoked', ?, NULL, ?,
				 'unacked', NULL, NULL, 0, NULL, NULL,
				 0, NULL, NULL, NULL, NULL, NULL,
				 NULL, NULL, NULL),
				(4, ?, 'remote-peer', 'fed-out', NULL, 'queued outbound federated payload', '{"hop":"relay-1"}',
				 'queued_for_peer', ?, NULL, NULL,
				 'unacked', NULL, NULL, 1, 90, NULL,
				 0, NULL, NULL, NULL, NULL, NULL,
				 ?, NULL, ?),
				(5, 'remote-sender', ?, 'fed-in', NULL, 'inbound federated payload', '{}',
				 'delivered', ?, ?, NULL,
				 'unacked', NULL, NULL, 1, 60, ?,
				 1, NULL, NULL, NULL, NULL, NULL,
				 ?, 42, ?)
		`,
			alice.String(), bob.String(), t1.Int64(), unreadAlertAt.Int64(), t2.Int64(),
			bob.String(), alice.String(), t1.Int64(), t2.Int64(), t3.Int64(), ackDeadlineMs,
			alice.String(), bob.String(), t1.Int64(), t2.Int64(),
			alice.String(), t2.Int64(), originNode.String(), outboundEnv.String(),
			bob.String(), t3.Int64(), t4.Int64(), fedInDeadlineMs, originNode.String(), inboundEnv.String(),
		); err != nil {
			return err
		}

		if _, err := db.Exec(`
			INSERT INTO mcp_sessions (mcp_session_id, initialize_params_json, bound_session_id, session_epoch, updated_at_ms)
			VALUES
				('mcp-alice-1', '{"protocolVersion":"2025-03-26","clientInfo":{"name":"claude"}}', ?, ?, ?),
				('mcp-detached-1', '{"protocolVersion":"2025-03-26","clientInfo":{"name":"probe"}}', NULL, ?, ?)
		`,
			alice.String(), regAlice.Session.SessionEpoch, t3.Int64(),
			core.DefaultSessionEpoch, t2.Int64(),
		); err != nil {
			return err
		}

		if _, err := db.Exec("UPDATE sqlite_sequence SET seq = ? WHERE name = 'messages'", bumpedSeq); err != nil {
			return err
		}
		return nil
	}); err != nil {
		t.Fatalf("SeedLegacySqliteDB: %v", err)
	}

	return fixtureInfo{
		srcPath:        srcPath,
		refStore:       store,
		alice:          alice,
		bob:            bob,
		carol:          carol,
		aliceSecret:    regAlice.SessionSecret,
		bobSecret:      regBob.SessionSecret,
		carolSecret:    carolSecret,
		fedOriginNode:  originNode,
		fedInboundEnv:  inboundEnv,
		fedOutboundEnv: outboundEnv,
		now:            t4,
		expectedNextID: bumpedSeq + 1,
	}
}

func TestMigrateSqliteToBboltFullParity(t *testing.T) {
	dir := t.TempDir()
	fx := buildPopulatedSqliteFixture(t, dir)
	dstPath := filepath.Join(dir, "nested", "broker.bbolt")

	// Capture baseline BrokerStore query outputs from the reference InMemoryStore.
	refStore := fx.refStore

	const ttl uint64 = 3600
	wantSessions, err := refStore.ListSessions(fx.now, ttl)
	if err != nil {
		t.Fatalf("refStore ListSessions: %v", err)
	}
	wantAliceMsgs, err := refStore.ListMessages(core.MessageHistoryQuery{
		CallerSession: fx.alice,
		Limit:         100,
	})
	if err != nil {
		t.Fatalf("refStore ListMessages(alice): %v", err)
	}
	wantBobMsgs, err := refStore.ListMessages(core.MessageHistoryQuery{
		CallerSession: fx.bob,
		Limit:         100,
	})
	if err != nil {
		t.Fatalf("refStore ListMessages(bob): %v", err)
	}
	qCtx := query.StorageQueryContext{
		Now:               fx.now,
		DefaultTTLSeconds: ttl,
		CallerSession:     &fx.alice,
	}
	wantQueryMsgs, err := refStore.Query(query.Query{
		View:        query.QueryViewMessages,
		IncludeBody: boolPtr(true),
	}, qCtx)
	if err != nil {
		t.Fatalf("refStore Query(messages): %v", err)
	}
	wantQuerySessions, err := refStore.Query(query.Query{
		View: query.QueryViewSessions,
	}, qCtx)
	if err != nil {
		t.Fatalf("refStore Query(sessions): %v", err)
	}
	wantMcpAlice, err := refStore.LoadMcpSession("mcp-alice-1")
	if err != nil {
		t.Fatalf("refStore LoadMcpSession(alice): %v", err)
	}
	wantMcpDetached, err := refStore.LoadMcpSession("mcp-detached-1")
	if err != nil {
		t.Fatalf("refStore LoadMcpSession(detached): %v", err)
	}
	wantBoundCount, err := refStore.CountMcpSessionsForBinding(fx.alice, wantMcpAlice.SessionEpoch)
	if err != nil {
		t.Fatalf("refStore CountMcpSessionsForBinding: %v", err)
	}

	srcHashBefore := fileSHA256(t, fx.srcPath)

	summary, err := MigrateSqliteToBbolt(Options{
		SourcePath:      fx.srcPath,
		DestinationPath: dstPath,
	})
	if err != nil {
		t.Fatalf("MigrateSqliteToBbolt: %v", err)
	}

	if summary.SchemaVersion != LatestSchemaVersion {
		t.Fatalf("expected schema_version %d, got %d", LatestSchemaVersion, summary.SchemaVersion)
	}
	if summary.Sessions != 3 || summary.SessionSecrets != 3 {
		t.Fatalf("unexpected session counts: %+v", summary)
	}
	if summary.Messages != 5 || summary.FederatedMessages != 2 {
		t.Fatalf("unexpected message counts: %+v", summary)
	}
	if summary.McpSessions != 2 {
		t.Fatalf("unexpected mcp_sessions count: %+v", summary)
	}
	if summary.MaxMessageID != 5 || summary.NextMessageID != fx.expectedNextID {
		t.Fatalf("unexpected message ID bounds: max=%d next=%d (want next=%d)", summary.MaxMessageID, summary.NextMessageID, fx.expectedNextID)
	}

	// Verify source broker.sqlite3 is completely untouched.
	if gotHash := fileSHA256(t, fx.srcPath); gotHash != srcHashBefore {
		t.Fatalf("source sqlite database was modified during read-only migration")
	}

	// Verify temp file was cleaned up and permissions are 0o700 / 0o600.
	if _, err := os.Stat(dstPath + ".tmp"); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("expected temp file %s to be removed, stat err=%v", dstPath+".tmp", err)
	}
	if runtime.GOOS != "windows" {
		dirInfo, err := os.Stat(filepath.Dir(dstPath))
		if err != nil {
			t.Fatalf("stat dest dir: %v", err)
		}
		if got := dirInfo.Mode().Perm(); got != 0o700 {
			t.Fatalf("expected dest dir perm 0700, got %#o", got)
		}
		dbInfo, err := os.Stat(dstPath)
		if err != nil {
			t.Fatalf("stat dest db: %v", err)
		}
		if got := dbInfo.Mode().Perm(); got != 0o600 {
			t.Fatalf("expected dest db perm 0600, got %#o", got)
		}
	}

	// Reopen migrated bbolt store and verify full BrokerStore query and auth parity.
	boltStore, err := bbolt.Open(dstPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open(migrated): %v", err)
	}
	defer func() { _ = boltStore.Close() }()

	gotSessions, err := boltStore.ListSessions(fx.now, ttl)
	if err != nil {
		t.Fatalf("bbolt ListSessions: %v", err)
	}
	if !reflect.DeepEqual(gotSessions, wantSessions) {
		t.Fatalf("ListSessions mismatch:\ngot:  %+v\nwant: %+v", gotSessions, wantSessions)
	}

	// Verify auth parity (positive + negative).
	for _, tc := range []struct {
		id     core.SessionId
		secret core.SessionSecret
		want   bool
	}{
		{fx.alice, fx.aliceSecret, true},
		{fx.bob, fx.bobSecret, true},
		{fx.carol, fx.carolSecret, true},
		{fx.alice, fx.bobSecret, false},
		{mustSessionID(t, "unknown-peer"), fx.aliceSecret, false},
	} {
		ok, err := boltStore.VerifySessionSecret(tc.id, tc.secret)
		if err != nil {
			t.Fatalf("VerifySessionSecret(%s): %v", tc.id, err)
		}
		if ok != tc.want {
			t.Fatalf("VerifySessionSecret(%s): got %v, want %v", tc.id, ok, tc.want)
		}
	}

	gotAliceMsgs, err := boltStore.ListMessages(core.MessageHistoryQuery{
		CallerSession: fx.alice,
		Limit:         100,
	})
	if err != nil {
		t.Fatalf("bbolt ListMessages(alice): %v", err)
	}
	if !reflect.DeepEqual(gotAliceMsgs, wantAliceMsgs) {
		t.Fatalf("ListMessages(alice) mismatch:\ngot:  %+v\nwant: %+v", gotAliceMsgs, wantAliceMsgs)
	}

	gotBobMsgs, err := boltStore.ListMessages(core.MessageHistoryQuery{
		CallerSession: fx.bob,
		Limit:         100,
	})
	if err != nil {
		t.Fatalf("bbolt ListMessages(bob): %v", err)
	}
	if !reflect.DeepEqual(gotBobMsgs, wantBobMsgs) {
		t.Fatalf("ListMessages(bob) mismatch:\ngot:  %+v\nwant: %+v", gotBobMsgs, wantBobMsgs)
	}

	gotQueryMsgs, err := boltStore.Query(query.Query{
		View:        query.QueryViewMessages,
		IncludeBody: boolPtr(true),
	}, qCtx)
	if err != nil {
		t.Fatalf("bbolt Query(messages): %v", err)
	}
	if !reflect.DeepEqual(gotQueryMsgs, wantQueryMsgs) {
		t.Fatalf("Query(messages) mismatch:\ngot:  %+v\nwant: %+v", gotQueryMsgs, wantQueryMsgs)
	}

	gotQuerySessions, err := boltStore.Query(query.Query{
		View: query.QueryViewSessions,
	}, qCtx)
	if err != nil {
		t.Fatalf("bbolt Query(sessions): %v", err)
	}
	if !reflect.DeepEqual(gotQuerySessions, wantQuerySessions) {
		t.Fatalf("Query(sessions) mismatch:\ngot:  %+v\nwant: %+v", gotQuerySessions, wantQuerySessions)
	}

	gotMcpAlice, err := boltStore.LoadMcpSession("mcp-alice-1")
	if err != nil {
		t.Fatalf("bbolt LoadMcpSession(alice): %v", err)
	}
	if !reflect.DeepEqual(gotMcpAlice, wantMcpAlice) {
		t.Fatalf("LoadMcpSession(alice) mismatch:\ngot:  %+v\nwant: %+v", gotMcpAlice, wantMcpAlice)
	}
	gotMcpDetached, err := boltStore.LoadMcpSession("mcp-detached-1")
	if err != nil {
		t.Fatalf("bbolt LoadMcpSession(detached): %v", err)
	}
	if !reflect.DeepEqual(gotMcpDetached, wantMcpDetached) {
		t.Fatalf("LoadMcpSession(detached) mismatch:\ngot:  %+v\nwant: %+v", gotMcpDetached, wantMcpDetached)
	}
	gotBoundCount, err := boltStore.CountMcpSessionsForBinding(fx.alice, wantMcpAlice.SessionEpoch)
	if err != nil {
		t.Fatalf("bbolt CountMcpSessionsForBinding: %v", err)
	}
	if gotBoundCount != wantBoundCount {
		t.Fatalf("CountMcpSessionsForBinding: got %d, want %d", gotBoundCount, wantBoundCount)
	}

	// Verify federated deduplication works immediately on the migrated bbolt store.
	dedup, err := boltStore.IngestFederatedMessage(storage.IngestFederatedMessageInput{
		OriginNode:  fx.fedOriginNode,
		EnvelopeID:  fx.fedInboundEnv,
		FromSession: mustSessionID(t, "remote-sender"),
		ToSession:   fx.bob,
		Body:        "duplicate delivery",
		Now:         mustTS(t, 1_700_000_010_000),
	})
	if err != nil {
		t.Fatalf("IngestFederatedMessage dedup check: %v", err)
	}
	if !dedup.Deduplicated {
		t.Fatalf("expected federated (origin_node, envelope_id) to deduplicate on migrated bbolt store")
	}

	// Verify monotonic next_message_id continues from sqlite_sequence + 1.
	nextMsg, err := boltStore.SendMessage(core.SendMessageInput{
		FromSession: fx.alice,
		ToSession:   fx.bob,
		Body:        "first post-migration message",
		Now:         mustTS(t, 1_700_000_011_000),
	})
	if err != nil {
		t.Fatalf("SendMessage on migrated store: %v", err)
	}
	if nextMsg.Message.ID.Int64() != fx.expectedNextID {
		t.Fatalf("expected post-migration message ID %d, got %d", fx.expectedNextID, nextMsg.Message.ID.Int64())
	}
}

func TestMigrateLegacySchema0001Compatibility(t *testing.T) {
	dir := t.TempDir()
	srcPath := filepath.Join(dir, "legacy_v1.sqlite3")
	dstPath := filepath.Join(dir, "broker.bbolt")

	migration0001, err := fs.ReadFile(agentelegraph.MigrationsFS, "migrations/0001_initial.sql")
	if err != nil {
		t.Fatalf("read embedded 0001_initial.sql: %v", err)
	}

	db, err := sql.Open("sqlite", srcPath)
	if err != nil {
		t.Fatalf("sql.Open: %v", err)
	}
	if _, err := db.Exec(string(migration0001)); err != nil {
		_ = db.Close()
		t.Fatalf("apply 0001_initial.sql: %v", err)
	}
	if _, err := db.Exec(`INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, 1700000000000)`); err != nil {
		_ = db.Close()
		t.Fatalf("insert schema_migrations: %v", err)
	}
	if _, err := db.Exec(`PRAGMA user_version = 1`); err != nil {
		_ = db.Close()
		t.Fatalf("set user_version: %v", err)
	}
	if _, err := db.Exec(`
		INSERT INTO sessions (session_id, vendor, workspace, description, supports_claude_channel, registered_at_ms, last_seen_at_ms)
		VALUES
			('alpha', 'claude', '/ws/a', 'legacy alpha', 1, 1700000000000, 1700000000500),
			('beta', 'codex', '/ws/b', NULL, 0, 1700000000000, 1700000000600);
		INSERT INTO messages (from_session, to_session, thread_id, body, metadata_json, delivery_state, created_at_ms, delivered_at_ms)
		VALUES
			('alpha', 'beta', 't1', 'legacy pending', '{"k":"v"}', 'pending', 1700000000700, NULL),
			('beta', 'alpha', NULL, 'legacy delivered', '{}', 'delivered', 1700000000800, 1700000000900);
	`); err != nil {
		_ = db.Close()
		t.Fatalf("seed v1 data: %v", err)
	}
	if err := db.Close(); err != nil {
		t.Fatalf("close v1 db: %v", err)
	}

	summary, err := MigrateSqliteToBbolt(Options{
		SourcePath:      srcPath,
		DestinationPath: dstPath,
	})
	if err != nil {
		t.Fatalf("MigrateSqliteToBbolt(v1): %v", err)
	}
	if summary.SchemaVersion != 1 || summary.Sessions != 2 || summary.Messages != 2 || summary.McpSessions != 0 {
		t.Fatalf("unexpected v1 migration summary: %+v", summary)
	}

	store, err := bbolt.Open(dstPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open(v1 migrated): %v", err)
	}
	defer func() { _ = store.Close() }()

	rec, err := store.GetSession(mustSessionID(t, "alpha"))
	if err != nil || rec == nil {
		t.Fatalf("GetSession(alpha): rec=%v err=%v", rec, err)
	}
	if rec.Mode != core.RegisterModeListen || rec.SessionEpoch != core.DefaultSessionEpoch {
		t.Fatalf("unexpected legacy defaults for alpha: mode=%s epoch=%d", rec.Mode, rec.SessionEpoch)
	}
	msgs, err := store.ListMessages(core.MessageHistoryQuery{
		CallerSession: mustSessionID(t, "alpha"),
		Limit:         10,
	})
	if err != nil {
		t.Fatalf("ListMessages: %v", err)
	}
	if len(msgs) != 2 {
		t.Fatalf("expected 2 migrated messages, got %d", len(msgs))
	}
}

func TestMigrateSchemaVersionTooNewFailsClosed(t *testing.T) {
	dir := t.TempDir()
	fx := buildPopulatedSqliteFixture(t, dir)

	db, err := sql.Open("sqlite", fx.srcPath)
	if err != nil {
		t.Fatalf("sql.Open: %v", err)
	}
	if _, err := db.Exec("PRAGMA user_version = 99"); err != nil {
		_ = db.Close()
		t.Fatalf("bump user_version: %v", err)
	}
	if err := db.Close(); err != nil {
		t.Fatalf("close db: %v", err)
	}

	dstPath := filepath.Join(dir, "broker.bbolt")
	_, err = MigrateSqliteToBbolt(Options{
		SourcePath:      fx.srcPath,
		DestinationPath: dstPath,
	})
	if !storage.IsStorageErrorKind(err, storage.ErrKindSchemaVersionTooNew) {
		t.Fatalf("expected ErrKindSchemaVersionTooNew, got %v", err)
	}
	if _, statErr := os.Stat(dstPath); !errors.Is(statErr, os.ErrNotExist) {
		t.Fatalf("expected no destination file on schema failure, stat err=%v", statErr)
	}
}

func TestMigrateInterruptionAndOverwriteProtection(t *testing.T) {
	dir := t.TempDir()
	fx := buildPopulatedSqliteFixture(t, dir)
	dstPath := filepath.Join(dir, "broker.bbolt")

	srcHashBefore := fileSHA256(t, fx.srcPath)

	// 1. Simulate interruption immediately before atomic rename.
	simulatedErr := errors.New("simulated power loss before rename")
	_, err := MigrateSqliteToBbolt(Options{
		SourcePath:      fx.srcPath,
		DestinationPath: dstPath,
		beforeRenameHook: func(tmpPath string) error {
			if _, statErr := os.Stat(tmpPath); statErr != nil {
				t.Errorf("expected temp file %s to exist before rename: %v", tmpPath, statErr)
			}
			return simulatedErr
		},
	})
	if !errors.Is(err, simulatedErr) {
		t.Fatalf("expected simulated error, got %v", err)
	}
	if _, statErr := os.Stat(dstPath); !errors.Is(statErr, os.ErrNotExist) {
		t.Fatalf("expected no partial destination file %s after aborted migration, stat err=%v", dstPath, statErr)
	}
	if _, statErr := os.Stat(dstPath + ".tmp"); !errors.Is(statErr, os.ErrNotExist) {
		t.Fatalf("expected temp file %s to be cleaned up after aborted migration, stat err=%v", dstPath+".tmp", statErr)
	}
	if gotHash := fileSHA256(t, fx.srcPath); gotHash != srcHashBefore {
		t.Fatalf("source sqlite database changed after aborted migration")
	}

	// 2. Complete a clean migration.
	if _, err := MigrateSqliteToBbolt(Options{
		SourcePath:      fx.srcPath,
		DestinationPath: dstPath,
	}); err != nil {
		t.Fatalf("initial migration failed: %v", err)
	}
	dstHashBefore := fileSHA256(t, dstPath)

	// 3. Refuse to overwrite existing broker.bbolt without Force.
	_, err = MigrateSqliteToBbolt(Options{
		SourcePath:      fx.srcPath,
		DestinationPath: dstPath,
		Force:           false,
	})
	if !errors.Is(err, ErrDestinationExists) {
		t.Fatalf("expected ErrDestinationExists, got %v", err)
	}
	if gotHash := fileSHA256(t, dstPath); gotHash != dstHashBefore {
		t.Fatalf("existing destination bbolt was modified despite Force=false")
	}

	// 4. Allow overwrite when Force is true.
	summary, err := MigrateSqliteToBbolt(Options{
		SourcePath:      fx.srcPath,
		DestinationPath: dstPath,
		Force:           true,
	})
	if err != nil {
		t.Fatalf("forced overwrite failed: %v", err)
	}
	if summary.Messages != 5 {
		t.Fatalf("unexpected forced migration summary: %+v", summary)
	}
}

func TestAutoMigrateIfNeeded(t *testing.T) {
	t.Run("disabled", func(t *testing.T) {
		dir := t.TempDir()
		fx := buildPopulatedSqliteFixture(t, dir)
		dstPath := filepath.Join(dir, "broker.bbolt")

		res, err := AutoMigrateIfNeeded(config.StorageConfig{
			DBPath:            fx.srcPath,
			BboltPath:         dstPath,
			AutoMigrateSqlite: false,
		})
		if err != nil {
			t.Fatalf("AutoMigrateIfNeeded(disabled): %v", err)
		}
		if res.Migrated || res.Summary != nil {
			t.Fatalf("expected no migration when disabled, got %+v", res)
		}
		if _, statErr := os.Stat(dstPath); !errors.Is(statErr, os.ErrNotExist) {
			t.Fatalf("expected destination absent when disabled, stat err=%v", statErr)
		}
	})

	t.Run("source absent", func(t *testing.T) {
		dir := t.TempDir()
		res, err := AutoMigrateIfNeeded(config.StorageConfig{
			DBPath:            filepath.Join(dir, "missing.sqlite3"),
			BboltPath:         filepath.Join(dir, "broker.bbolt"),
			AutoMigrateSqlite: true,
		})
		if err != nil {
			t.Fatalf("AutoMigrateIfNeeded(source absent): %v", err)
		}
		if res.Migrated {
			t.Fatalf("expected Migrated=false when source is absent")
		}
	})

	t.Run("target exists", func(t *testing.T) {
		dir := t.TempDir()
		fx := buildPopulatedSqliteFixture(t, dir)
		dstPath := filepath.Join(dir, "broker.bbolt")

		existingStore, err := bbolt.Open(dstPath, nil)
		if err != nil {
			t.Fatalf("create existing bbolt: %v", err)
		}
		if err := existingStore.Close(); err != nil {
			t.Fatalf("close existing bbolt: %v", err)
		}
		existingHash := fileSHA256(t, dstPath)

		res, err := AutoMigrateIfNeeded(config.StorageConfig{
			DBPath:            fx.srcPath,
			BboltPath:         dstPath,
			AutoMigrateSqlite: true,
		})
		if err != nil {
			t.Fatalf("AutoMigrateIfNeeded(target exists): %v", err)
		}
		if res.Migrated {
			t.Fatalf("expected Migrated=false when target exists")
		}
		if gotHash := fileSHA256(t, dstPath); gotHash != existingHash {
			t.Fatalf("existing bbolt was modified when AutoMigrateIfNeeded should have been a no-op")
		}
	})

	t.Run("happy path and idempotent second call", func(t *testing.T) {
		dir := t.TempDir()
		fx := buildPopulatedSqliteFixture(t, dir)
		dstPath := filepath.Join(dir, "broker.bbolt")
		srcHash := fileSHA256(t, fx.srcPath)

		cfg := config.StorageConfig{
			DBPath:            fx.srcPath,
			BboltPath:         dstPath,
			AutoMigrateSqlite: true,
		}
		res, err := AutoMigrateIfNeeded(cfg)
		if err != nil {
			t.Fatalf("AutoMigrateIfNeeded(happy): %v", err)
		}
		if !res.Migrated || res.Summary == nil {
			t.Fatalf("expected Migrated=true with summary, got %+v", res)
		}
		if res.Summary.Sessions != 3 || res.Summary.Messages != 5 {
			t.Fatalf("unexpected auto-migrate summary: %+v", res.Summary)
		}
		if gotHash := fileSHA256(t, fx.srcPath); gotHash != srcHash {
			t.Fatalf("source sqlite modified during auto-migrate")
		}

		// Second call must be a no-op since broker.bbolt now exists.
		res2, err := AutoMigrateIfNeeded(cfg)
		if err != nil {
			t.Fatalf("AutoMigrateIfNeeded(second call): %v", err)
		}
		if res2.Migrated {
			t.Fatalf("expected second AutoMigrateIfNeeded call to be a no-op")
		}
	})
}
