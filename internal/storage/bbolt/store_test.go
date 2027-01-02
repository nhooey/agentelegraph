package bbolt

import (
	"bytes"
	"errors"
	"os"
	"path/filepath"
	"reflect"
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

func TestFederationIndexLookupRebuildFallbackAndDeleteCleanup(t *testing.T) {
	dbPath := filepath.Join(t.TempDir(), "fed-index.bbolt")
	store, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("Open: %v", err)
	}

	alice := mustSessionID(t, "alice")
	bob := mustSessionID(t, "bob")
	tempPeer := mustSessionID(t, "temp-peer")
	for _, sid := range []core.SessionId{alice, bob, tempPeer} {
		if _, err := store.Register(core.RegisterInput{
			SessionID:       sid,
			Vendor:          mustVendor(t, "claude"),
			Workspace:       "/repo/test",
			Mode:            core.RegisterModeListen,
			GeneratedSecret: mustSecret(t, "sec-"+sid.String()),
			Now:             mustTS(t, 1_000),
		}); err != nil {
			t.Fatalf("Register(%s): %v", sid, err)
		}
	}

	originA := mustNodeID(t, "node-a")
	originB := mustNodeID(t, "node-b")
	envOut := mustEnvelopeID(t, 1_100, 1)
	envIn := mustEnvelopeID(t, 1_200, 2)
	envTemp := mustEnvelopeID(t, 1_300, 3)
	envUnchanged := mustEnvelopeID(t, 1_400, 4)

	outStored, err := store.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:  originA,
		EnvelopeID:  envOut,
		FromSession: alice,
		ToSession:   mustSessionID(t, "carol@node-b"),
		Body:        "outbound-1",
		Now:         mustTS(t, 1_100),
	})
	if err != nil {
		t.Fatalf("RecordFederatedOutbound: %v", err)
	}
	inStored, err := store.IngestFederatedMessage(storage.IngestFederatedMessageInput{
		OriginNode:  originB,
		EnvelopeID:  envIn,
		FromSession: mustSessionID(t, "carol@node-b"),
		ToSession:   bob,
		Body:        "inbound-1",
		Now:         mustTS(t, 1_200),
	})
	if err != nil {
		t.Fatalf("IngestFederatedMessage: %v", err)
	}

	lookupDisk := func(s *BboltStore, origin core.NodeId, env core.EnvelopeId) (core.MessageId, bool, error) {
		var id core.MessageId
		var ok bool
		var lookupErr error
		_ = s.WithRLock(func(core.BrokerState) error {
			id, ok, lookupErr = s.lookupFederationIndexOnDiskLocked(origin, env)
			return nil
		})
		return id, ok, lookupErr
	}

	// Verify O(1) on-disk bucketFederationIndex entries exist for both messages.
	gotOutID, okOut, errOut := lookupDisk(store, originA, envOut)
	gotInID, okIn, errIn := lookupDisk(store, originB, envIn)
	if errOut != nil || !okOut || gotOutID != outStored.Message.ID {
		t.Fatalf("on-disk fed index lookup (outbound): id=%s ok=%v err=%v want=%s", gotOutID, okOut, errOut, outStored.Message.ID)
	}
	if errIn != nil || !okIn || gotInID != inStored.Message.ID {
		t.Fatalf("on-disk fed index lookup (inbound): id=%s ok=%v err=%v want=%s", gotInID, okIn, errIn, inStored.Message.ID)
	}

	// Runtime fallback: delete the on-disk index key while store stays open; Promote must still succeed and repair it.
	if err := store.db.Update(func(tx *bolt.Tx) error {
		return tx.Bucket(bucketFederationIndex).Delete(encodeFederationKey(originA, envOut))
	}); err != nil {
		t.Fatalf("delete on-disk fed index key: %v", err)
	}
	promoted, err := store.PromoteFederatedOutboundToPending(originA, envOut)
	if err != nil || promoted.Status != storage.FederatedStateApplied || promoted.Message == nil || promoted.Message.ID != outStored.Message.ID {
		t.Fatalf("PromoteFederatedOutboundToPending fallback failed: res=%+v err=%v", promoted, err)
	}
	repairedID, okRepaired, errRepaired := lookupDisk(store, originA, envOut)
	if errRepaired != nil || !okRepaired || repairedID != outStored.Message.ID {
		t.Fatalf("expected on-disk fed index repaired on update: id=%s ok=%v err=%v", repairedID, okRepaired, errRepaired)
	}

	// Close, simulate a pre-existing unindexed v1 DB (wipe bucketFederationIndex, inject stale & mismatched entries), then reopen.
	if err := store.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	rawDB, err := bolt.Open(dbPath, 0o600, nil)
	if err != nil {
		t.Fatalf("raw bolt.Open: %v", err)
	}
	staleOrigin := mustNodeID(t, "node-stale")
	staleEnv := mustEnvelopeID(t, 1_999, 99)
	if err := rawDB.Update(func(tx *bolt.Tx) error {
		if err := tx.DeleteBucket(bucketFederationIndex); err != nil {
			return err
		}
		fb, err := tx.CreateBucket(bucketFederationIndex)
		if err != nil {
			return err
		}
		// Inject a stale orphan entry and a mismatched ID for originA/envOut; omit originB/envIn completely.
		if err := fb.Put(encodeFederationKey(staleOrigin, staleEnv), encodeUint64(99_999)); err != nil {
			return err
		}
		return fb.Put(encodeFederationKey(originA, envOut), encodeUint64(77_777))
	}); err != nil {
		_ = rawDB.Close()
		t.Fatalf("corrupt federation_index: %v", err)
	}
	if err := rawDB.Close(); err != nil {
		t.Fatalf("close rawDB: %v", err)
	}

	reopened, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("Open rebuilt v1 DB: %v", err)
	}
	defer func() { _ = reopened.Close() }()

	// Verify initAndHydrate rebuilt missing entries, fixed mismatched IDs, and purged stale orphans.
	gotOutID, okOut, errOut = lookupDisk(reopened, originA, envOut)
	gotInID, okIn, errIn = lookupDisk(reopened, originB, envIn)
	_, okStale, errStale := lookupDisk(reopened, staleOrigin, staleEnv)
	if errOut != nil || !okOut || gotOutID != outStored.Message.ID {
		t.Fatalf("rebuilt fed index mismatch (outbound): id=%s ok=%v err=%v", gotOutID, okOut, errOut)
	}
	if errIn != nil || !okIn || gotInID != inStored.Message.ID {
		t.Fatalf("rebuilt fed index mismatch (inbound): id=%s ok=%v err=%v", gotInID, okIn, errIn)
	}
	if errStale != nil || okStale {
		t.Fatalf("expected stale orphan index entry deleted on open: ok=%v err=%v", okStale, errStale)
	}

	// Delivery receipt and ack succeed through the rebuilt index.
	receipt, err := reopened.ApplyFederatedDeliveryReceipt(storage.ApplyFederatedDeliveryReceiptInput{
		OriginNode:  originA,
		EnvelopeID:  envOut,
		RemoteNode:  originB,
		DeliveredAt: mustTS(t, 2_000),
	})
	if err != nil || receipt.Status != storage.FederatedStateApplied {
		t.Fatalf("ApplyFederatedDeliveryReceipt after rebuild: res=%+v err=%v", receipt, err)
	}

	// Verify DeleteMessages cleans up bucketFederationIndex.
	if deleted, err := reopened.DeleteMessages([]core.MessageId{outStored.Message.ID}); err != nil || deleted != 1 {
		t.Fatalf("DeleteMessages: deleted=%d err=%v", deleted, err)
	}
	if _, stillIndexed, _ := lookupDisk(reopened, originA, envOut); stillIndexed {
		t.Fatal("expected DeleteMessages to remove federation_index entry")
	}
	afterDel, err := reopened.PromoteFederatedOutboundToPending(originA, envOut)
	if err != nil || afterDel.Status != storage.FederatedStateNotFound {
		t.Fatalf("expected FederatedStateNotFound after DeleteMessages, got res=%+v err=%v", afterDel, err)
	}

	// Verify DeleteMessagesIfUnchanged cleans up bucketFederationIndex.
	unchangedStored, err := reopened.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:  originA,
		EnvelopeID:  envUnchanged,
		FromSession: alice,
		ToSession:   mustSessionID(t, "carol@node-b"),
		Body:        "outbound-unchanged",
		Now:         mustTS(t, 2_100),
	})
	if err != nil {
		t.Fatalf("RecordFederatedOutbound(unchanged): %v", err)
	}
	if deleted, skipped, err := reopened.DeleteMessagesIfUnchanged([]core.MessageRecord{unchangedStored.Message}); err != nil || deleted != 1 || len(skipped) != 0 {
		t.Fatalf("DeleteMessagesIfUnchanged: deleted=%d skipped=%v err=%v", deleted, skipped, err)
	}
	if _, stillIndexed, _ := lookupDisk(reopened, originA, envUnchanged); stillIndexed {
		t.Fatal("expected DeleteMessagesIfUnchanged to remove federation_index entry")
	}

	// Verify PruneExpired cleans up bucketFederationIndex for expired recipient messages.
	if _, err := reopened.IngestFederatedMessage(storage.IngestFederatedMessageInput{
		OriginNode:  originB,
		EnvelopeID:  envTemp,
		FromSession: mustSessionID(t, "carol@node-b"),
		ToSession:   tempPeer,
		Body:        "to-be-pruned",
		Now:         mustTS(t, 2_200),
	}); err != nil {
		t.Fatalf("IngestFederatedMessage(tempPeer): %v", err)
	}
	// Refresh alice and bob so only tempPeer expires.
	if _, err := reopened.SendMessage(core.SendMessageInput{FromSession: alice, ToSession: bob, Body: "keep-alice", Now: mustTS(t, 90_000)}); err != nil {
		t.Fatalf("SendMessage keep-alice: %v", err)
	}
	if _, err := reopened.DrainUnread(bob, mustTS(t, 90_000), core.DisabledRedeliveryPolicy()); err != nil {
		t.Fatalf("DrainUnread keep-bob: %v", err)
	}
	pruned, err := reopened.PruneExpired(mustTS(t, 100_000), 60)
	if err != nil || pruned != 1 {
		t.Fatalf("PruneExpired: pruned=%d err=%v", pruned, err)
	}
	if _, stillIndexed, _ := lookupDisk(reopened, originB, envTemp); stillIndexed {
		t.Fatal("expected PruneExpired to remove federation_index entry")
	}
}

func TestCommitFailureRollsBackAtomically(t *testing.T) {
	dbPath := filepath.Join(t.TempDir(), "rollback.bbolt")
	store, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("Open: %v", err)
	}

	alice := mustSessionID(t, "alice")
	bob := mustSessionID(t, "bob")
	carol := mustSessionID(t, "carol")
	for _, sid := range []core.SessionId{alice, bob} {
		if _, err := store.Register(core.RegisterInput{
			SessionID:       sid,
			Vendor:          mustVendor(t, "claude"),
			Workspace:       "/repo/test",
			Mode:            core.RegisterModeListen,
			GeneratedSecret: mustSecret(t, "sec-"+sid.String()),
			Now:             mustTS(t, 1_000),
		}); err != nil {
			t.Fatalf("Register(%s): %v", sid, err)
		}
	}

	sent, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "baseline-msg",
		Now:         mustTS(t, 1_100),
	})
	if err != nil {
		t.Fatalf("SendMessage baseline: %v", err)
	}
	origin := mustNodeID(t, "node-a")
	env1 := mustEnvelopeID(t, 1_200, 1)
	fed1, err := store.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:  origin,
		EnvelopeID:  env1,
		FromSession: alice,
		ToSession:   mustSessionID(t, "remote@node-b"),
		Body:        "baseline-fed",
		Now:         mustTS(t, 1_200),
	})
	if err != nil {
		t.Fatalf("RecordFederatedOutbound baseline: %v", err)
	}
	if err := store.SaveMcpSession(storage.StoredMcpSession{
		McpSessionID:         "mcp-1",
		InitializeParamsJSON: `{}`,
		BoundSessionID:       &alice,
		SessionEpoch:         1,
		UpdatedAtMs:          mustTS(t, 1_300),
	}); err != nil {
		t.Fatalf("SaveMcpSession baseline: %v", err)
	}

	beforeState := store.State()
	beforeMcp, err := store.LoadMcpSession("mcp-1")
	if err != nil {
		t.Fatalf("LoadMcpSession baseline: %v", err)
	}

	// Inject deterministic commit failure inside bbolt.Update so both bbolt tx rollback
	// and StateEngine non-application are exercised.
	store.beforeCommit = func(storage.StateDelta) error {
		return errors.New("injected bbolt commit failure")
	}

	assertIOErr := func(op string, err error) {
		t.Helper()
		if !storage.IsStorageErrorKind(err, storage.ErrKindIo) {
			t.Fatalf("%s: expected ErrKindIo on commit failure, got %v", op, err)
		}
	}

	_, err = store.Register(core.RegisterInput{
		SessionID:       carol,
		Vendor:          mustVendor(t, "codex"),
		Workspace:       "/repo/test",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: mustSecret(t, "sec-carol"),
		Now:             mustTS(t, 2_000),
	})
	assertIOErr("Register", err)

	_, err = store.MarkSessionExited(alice, mustTS(t, 2_000))
	assertIOErr("MarkSessionExited", err)

	_, err = store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "must-roll-back",
		Now:         mustTS(t, 2_100),
	})
	assertIOErr("SendMessage", err)

	_, err = store.SendMessagesBatch([]core.SendMessageInput{
		{FromSession: alice, ToSession: bob, Body: "batch-1", Now: mustTS(t, 2_200)},
		{FromSession: alice, ToSession: bob, Body: "batch-2", Now: mustTS(t, 2_201)},
	})
	assertIOErr("SendMessagesBatch", err)

	_, err = store.DrainUnread(bob, mustTS(t, 2_300), core.DisabledRedeliveryPolicy())
	assertIOErr("DrainUnread", err)

	_, err = store.AckMessage(core.AckMessageInput{
		CallerSession: bob,
		MessageID:     sent.Message.ID,
		Status:        core.AckStatusAccepted,
		Now:           mustTS(t, 2_400),
	})
	assertIOErr("AckMessage", err)

	_, err = store.RevokeMessage(alice, sent.Message.ID, mustTS(t, 2_500))
	assertIOErr("RevokeMessage", err)

	_, err = store.MarkOutboundUnreadSurfaced(alice, []core.MessageId{sent.Message.ID}, mustTS(t, 2_600))
	assertIOErr("MarkOutboundUnreadSurfaced", err)

	assertIOErr("SaveMcpSession", store.SaveMcpSession(storage.StoredMcpSession{
		McpSessionID:         "mcp-2",
		InitializeParamsJSON: `{}`,
		UpdatedAtMs:          mustTS(t, 2_700),
	}))
	assertIOErr("BindMcpSession", store.BindMcpSession("mcp-1", bob, 2, mustTS(t, 2_800)))
	assertIOErr("DeleteMcpSession", store.DeleteMcpSession("mcp-1"))

	env2 := mustEnvelopeID(t, 2_900, 2)
	_, err = store.RecordFederatedOutbound(storage.RecordFederatedOutboundInput{
		OriginNode:  origin,
		EnvelopeID:  env2,
		FromSession: alice,
		ToSession:   mustSessionID(t, "remote@node-b"),
		Body:        "fed-must-roll-back",
		Now:         mustTS(t, 2_900),
	})
	assertIOErr("RecordFederatedOutbound", err)

	_, err = store.PromoteFederatedOutboundToPending(origin, env1)
	assertIOErr("PromoteFederatedOutboundToPending", err)

	_, err = store.PruneExpired(mustTS(t, 900_000), 60)
	assertIOErr("PruneExpired", err)

	_, err = store.DeleteMessages([]core.MessageId{sent.Message.ID})
	assertIOErr("DeleteMessages", err)

	_, _, err = store.DeleteMessagesIfUnchanged([]core.MessageRecord{fed1.Message})
	assertIOErr("DeleteMessagesIfUnchanged", err)

	// Clear fault injection and assert 100% rollback in memory AND on disk.
	store.beforeCommit = nil

	if !reflect.DeepEqual(store.State(), beforeState) {
		t.Fatalf("in-memory state mutated after commit failure:\n got: %#v\nwant: %#v", store.State(), beforeState)
	}
	afterMcp, err := store.LoadMcpSession("mcp-1")
	if err != nil || !reflect.DeepEqual(afterMcp, beforeMcp) {
		t.Fatalf("mcp-1 mutated after commit failure: got=%#v want=%#v err=%v", afterMcp, beforeMcp, err)
	}
	if mcp2, err := store.LoadMcpSession("mcp-2"); err != nil || mcp2 != nil {
		t.Fatalf("uncommitted mcp-2 leaked into memory: %#v err=%v", mcp2, err)
	}

	if err := store.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	reopened, err := Open(dbPath, nil)
	if err != nil {
		t.Fatalf("reopen after rollback: %v", err)
	}
	defer func() { _ = reopened.Close() }()

	if !reflect.DeepEqual(reopened.State(), beforeState) {
		t.Fatalf("on-disk state mutated after commit failure:\n got: %#v\nwant: %#v", reopened.State(), beforeState)
	}

	// Verify normal writes resume cleanly with the exact pre-failure NextMessageID.
	afterSent, err := reopened.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "post-rollback-ok",
		Now:         mustTS(t, 3_000),
	})
	if err != nil {
		t.Fatalf("SendMessage post-rollback: %v", err)
	}
	if afterSent.Message.ID.Int64() != beforeState.NextMessageID {
		t.Fatalf("NextMessageID drifted after rollback: got=%d want=%d", afterSent.Message.ID.Int64(), beforeState.NextMessageID)
	}
}
