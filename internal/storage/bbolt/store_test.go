package bbolt

import (
	"bytes"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	bolt "go.etcd.io/bbolt"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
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

func mustTS(t *testing.T, ms int64) core.TimestampMs {
	t.Helper()
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", ms, err)
	}
	return ts
}

func mustVendor(t *testing.T, raw string) core.ClientVendor {
	t.Helper()
	v, err := core.ParseClientVendor(raw)
	if err != nil {
		t.Fatalf("ParseClientVendor(%q): %v", raw, err)
	}
	return v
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

func TestPermissionsAndSchemaVersion(t *testing.T) {
	dbPath := filepath.Join(t.TempDir(), "nested", "dir", "broker.bbolt")
	store, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("Open: %v", err)
	}

	if err := store.HealthCheck(); err != nil {
		t.Fatalf("HealthCheck: %v", err)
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

	if err := store.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}

	// Simulate a future database format version and verify fail-closed open.
	rawDB, err := bolt.Open(dbPath, 0o600, nil)
	if err != nil {
		t.Fatalf("raw bolt.Open: %v", err)
	}
	if err := rawDB.Update(func(tx *bolt.Tx) error {
		return tx.Bucket(bucketMeta).Put(metaKeyFormatVersion, encodeUint64(uint64(FormatVersion+1)))
	}); err != nil {
		_ = rawDB.Close()
		t.Fatalf("bump format_version: %v", err)
	}
	if err := rawDB.Close(); err != nil {
		t.Fatalf("close rawDB: %v", err)
	}

	_, err = Open(dbPath, nil)
	if !storage.IsStorageErrorKind(err, storage.ErrKindSchemaVersionTooNew) {
		t.Fatalf("expected ErrKindSchemaVersionTooNew, got %v", err)
	}
}

func TestReopenPersistence(t *testing.T) {
	dbPath := filepath.Join(t.TempDir(), "broker.bbolt")
	store, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("Open: %v", err)
	}

	alice := mustSessionID(t, "alice")
	bob := mustSessionID(t, "bob")
	aliceSecret := mustSecret(t, "alice-secret-123")
	bobSecret := mustSecret(t, "bob-secret-456")

	if _, err := store.Register(core.RegisterInput{
		SessionID:       alice,
		Vendor:          mustVendor(t, "claude"),
		Workspace:       "/repo/alice",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: aliceSecret,
		Metadata:        map[string]string{"role": "sender"},
		Now:             mustTS(t, 1000),
	}); err != nil {
		t.Fatalf("Register alice: %v", err)
	}
	if _, err := store.Register(core.RegisterInput{
		SessionID:       bob,
		Vendor:          mustVendor(t, "codex"),
		Workspace:       "/repo/bob",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: bobSecret,
		Now:             mustTS(t, 1000),
	}); err != nil {
		t.Fatalf("Register bob: %v", err)
	}

	thread := "thread-1"
	sent, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		ThreadID:    &thread,
		Body:        "hello persisted",
		Metadata:    map[string]string{"k": "v"},
		Now:         mustTS(t, 1100),
	})
	if err != nil {
		t.Fatalf("SendMessage: %v", err)
	}

	origin := mustNodeID(t, "node-a")
	env := mustEnvelopeID(t, 1200, 1)
	fed, err := store.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:  origin,
		EnvelopeID:  env,
		FromSession: alice,
		ToSession:   mustSessionID(t, "carol@node-b"),
		Body:        "federated hello",
		Now:         mustTS(t, 1200),
	})
	if err != nil {
		t.Fatalf("RecordFederatedOutbound: %v", err)
	}

	if err := store.SaveMcpSession(storage.StoredMcpSession{
		McpSessionID:         "mcp-1",
		InitializeParamsJSON: `{"clientInfo":{"name":"test"}}`,
		BoundSessionID:       &alice,
		SessionEpoch:         1,
		UpdatedAtMs:          mustTS(t, 1250),
	}); err != nil {
		t.Fatalf("SaveMcpSession: %v", err)
	}

	if err := store.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}

	reopened, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("reopen: %v", err)
	}
	defer func() { _ = reopened.Close() }()

	ok, err := reopened.VerifySessionSecret(alice, aliceSecret)
	if err != nil || !ok {
		t.Fatalf("VerifySessionSecret after reopen: ok=%v err=%v", ok, err)
	}
	gotMsg, err := reopened.GetMessage(bob, sent.Message.ID)
	if err != nil {
		t.Fatalf("GetMessage after reopen: %v", err)
	}
	if gotMsg.Body != "hello persisted" || gotMsg.Metadata["k"] != "v" {
		t.Fatalf("unexpected reopened message: %+v", gotMsg)
	}

	// Verify federated deduplication and federation_index survived reopen.
	dupFed, err := reopened.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:  origin,
		EnvelopeID:  env,
		FromSession: alice,
		ToSession:   mustSessionID(t, "carol@node-b"),
		Body:        "federated hello",
		Now:         mustTS(t, 1300),
	})
	if err != nil {
		t.Fatalf("RecordFederatedOutbound dup after reopen: %v", err)
	}
	if !dupFed.Deduplicated || dupFed.Message.ID != fed.Message.ID {
		t.Fatalf("expected deduplicated federated message %s, got %+v", fed.Message.ID, dupFed)
	}

	mcpRec, err := reopened.LoadMcpSession("mcp-1")
	if err != nil || mcpRec == nil || mcpRec.BoundSessionID == nil || *mcpRec.BoundSessionID != alice {
		t.Fatalf("unexpected reopened mcp session: %+v, err=%v", mcpRec, err)
	}

	// Delete messages and verify next_message_id stays strictly monotonic after reopen.
	deletedCount, err := reopened.DeleteMessages([]core.MessageId{sent.Message.ID, fed.Message.ID})
	if err != nil || deletedCount != 2 {
		t.Fatalf("DeleteMessages: count=%d err=%v", deletedCount, err)
	}
	nextSent, err := reopened.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "monotonic id",
		Now:         mustTS(t, 1400),
	})
	if err != nil {
		t.Fatalf("SendMessage after delete: %v", err)
	}
	if nextSent.Message.ID.Int64() <= fed.Message.ID.Int64() {
		t.Fatalf("expected monotonic id > %d, got %d", fed.Message.ID.Int64(), nextSent.Message.ID.Int64())
	}
}

func TestCompactReclaimsSpaceAndPreservesState(t *testing.T) {
	dbPath := filepath.Join(t.TempDir(), "compact.bbolt")
	store, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("Open: %v", err)
	}
	defer func() { _ = store.Close() }()

	alice := mustSessionID(t, "alice")
	bob := mustSessionID(t, "bob")
	if _, err := store.Register(core.RegisterInput{
		SessionID:       alice,
		Vendor:          mustVendor(t, "claude"),
		Workspace:       "/repo/alice",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: mustSecret(t, "sec-a"),
		Now:             mustTS(t, 1000),
	}); err != nil {
		t.Fatalf("Register alice: %v", err)
	}
	if _, err := store.Register(core.RegisterInput{
		SessionID:       bob,
		Vendor:          mustVendor(t, "codex"),
		Workspace:       "/repo/bob",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: mustSecret(t, "sec-b"),
		Now:             mustTS(t, 1000),
	}); err != nil {
		t.Fatalf("Register bob: %v", err)
	}

	largePayload := strings.Repeat("x", 16*1024)
	var toDelete []core.MessageId
	var keepID core.MessageId
	for i := range 64 {
		res, err := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        largePayload,
			Now:         mustTS(t, int64(2000+i)),
		})
		if err != nil {
			t.Fatalf("SendMessage %d: %v", i, err)
		}
		if i < 60 {
			toDelete = append(toDelete, res.Message.ID)
		} else {
			keepID = res.Message.ID
		}
	}

	if _, err := store.DeleteMessages(toDelete); err != nil {
		t.Fatalf("DeleteMessages: %v", err)
	}

	sizeBefore, err := store.FileSize()
	if err != nil {
		t.Fatalf("FileSize before compact: %v", err)
	}

	if err := store.Compact(0); err != nil {
		t.Fatalf("Compact: %v", err)
	}

	sizeAfter, err := store.FileSize()
	if err != nil {
		t.Fatalf("FileSize after compact: %v", err)
	}
	if sizeAfter >= sizeBefore {
		t.Fatalf("expected compacted file size (%d) to be smaller than pre-compact size (%d)", sizeAfter, sizeBefore)
	}

	if runtime.GOOS != "windows" {
		info, err := os.Stat(dbPath)
		if err != nil {
			t.Fatalf("stat compacted db: %v", err)
		}
		if got := info.Mode().Perm(); got != 0o600 {
			t.Fatalf("expected 0600 after compact, got %#o", got)
		}
	}

	// Verify kept message is readable and persists across reopen.
	got, err := store.GetMessage(bob, keepID)
	if err != nil {
		t.Fatalf("GetMessage after compact: %v", err)
	}
	if len(got.Body) != len(largePayload) {
		t.Fatalf("unexpected body length after compact: %d", len(got.Body))
	}
	if err := store.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	reopened, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("reopen after compact: %v", err)
	}
	defer func() { _ = reopened.Close() }()
	if _, err := reopened.GetMessage(bob, keepID); err != nil {
		t.Fatalf("GetMessage after compact+reopen: %v", err)
	}
}

func TestWriteSnapshotAndRestore(t *testing.T) {
	dir := t.TempDir()
	srcPath := filepath.Join(dir, "src.bbolt")
	store, err := Open(srcPath, nil)
	if err != nil {
		t.Fatalf("Open src: %v", err)
	}
	defer func() { _ = store.Close() }()

	alice := mustSessionID(t, "alice")
	bob := mustSessionID(t, "bob")
	if _, err := store.Register(core.RegisterInput{
		SessionID:       alice,
		Vendor:          mustVendor(t, "claude"),
		Workspace:       "/repo/alice",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: mustSecret(t, "sec-a"),
		Now:             mustTS(t, 1000),
	}); err != nil {
		t.Fatalf("Register alice: %v", err)
	}
	if _, err := store.Register(core.RegisterInput{
		SessionID:       bob,
		Vendor:          mustVendor(t, "codex"),
		Workspace:       "/repo/bob",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: mustSecret(t, "sec-b"),
		Now:             mustTS(t, 1000),
	}); err != nil {
		t.Fatalf("Register bob: %v", err)
	}
	sent, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "snapshot payload",
		Now:         mustTS(t, 1500),
	})
	if err != nil {
		t.Fatalf("SendMessage: %v", err)
	}

	var buf bytes.Buffer
	written, err := store.WriteSnapshot(&buf)
	if err != nil {
		t.Fatalf("WriteSnapshot: %v", err)
	}
	if written <= 0 || int64(buf.Len()) != written {
		t.Fatalf("unexpected snapshot byte count: written=%d len=%d", written, buf.Len())
	}

	restoredPath := filepath.Join(dir, "restored.bbolt")
	if err := os.WriteFile(restoredPath, buf.Bytes(), 0o600); err != nil {
		t.Fatalf("write restored snapshot: %v", err)
	}

	restored, err := Open(restoredPath, nil)
	if err != nil {
		t.Fatalf("Open restored: %v", err)
	}
	defer func() { _ = restored.Close() }()

	got, err := restored.GetMessage(bob, sent.Message.ID)
	if err != nil {
		t.Fatalf("GetMessage from restored snapshot: %v", err)
	}
	if got.Body != "snapshot payload" {
		t.Fatalf("unexpected restored body: %q", got.Body)
	}
	ok, err := restored.VerifySessionSecret(alice, mustSecret(t, "sec-a"))
	if err != nil || !ok {
		t.Fatalf("VerifySessionSecret from restored snapshot: ok=%v err=%v", ok, err)
	}
}

func TestCodecDeterministicJSON(t *testing.T) {
	msg := core.MessageRecord{
		ID:          func() core.MessageId { id, _ := core.NewMessageId(42); return id }(),
		FromSession: mustSessionID(t, "alice"),
		ToSession:   mustSessionID(t, "bob"),
		Body:        "hello",
		Metadata:    map[string]string{"z": "last", "a": "first", "m": "middle"},
		Status:      core.PendingStatus(),
		CreatedAt:   mustTS(t, 5000),
		AckState:    core.AckStateUnacked,
	}
	first, err := encodeMessageRecord(msg)
	if err != nil {
		t.Fatalf("encodeMessageRecord first: %v", err)
	}
	for range 10 {
		next, err := encodeMessageRecord(msg)
		if err != nil {
			t.Fatalf("encodeMessageRecord next: %v", err)
		}
		if !bytes.Equal(first, next) {
			t.Fatalf("non-deterministic JSON encoding:\nfirst: %s\nnext:  %s", first, next)
		}
	}
}
