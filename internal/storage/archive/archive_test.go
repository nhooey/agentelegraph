package archive_test

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/google/uuid"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/retention"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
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

func mustTimestampMs(t *testing.T, ts time.Time) core.TimestampMs {
	t.Helper()
	ms, err := core.NewTimestampMs(ts.UTC().UnixMilli())
	if err != nil {
		t.Fatalf("NewTimestampMs: %v", err)
	}
	return ms
}

func mustMessageID(t *testing.T, id int64) core.MessageId {
	t.Helper()
	mid, err := core.NewMessageId(id)
	if err != nil {
		t.Fatalf("NewMessageId(%d): %v", id, err)
	}
	return mid
}

func mustRegister(t *testing.T, store *bbolt.BboltStore, id string, now core.TimestampMs) core.SessionId {
	t.Helper()
	sid := mustSessionID(t, id)
	vendor, err := core.ParseClientVendor("claude")
	if err != nil {
		t.Fatalf("ParseClientVendor: %v", err)
	}
	secret, err := core.ParseSessionSecret("secret-" + id)
	if err != nil {
		t.Fatalf("ParseSessionSecret: %v", err)
	}
	if _, err := store.Register(core.RegisterInput{
		SessionID:       sid,
		Vendor:          vendor,
		Workspace:       "/workspace/test",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: secret,
		Now:             now,
	}); err != nil {
		t.Fatalf("Register(%s): %v", id, err)
	}
	return sid
}

func TestArchiveZstdRoundTripAndDeterministicUUIDv7(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "archive")
	w := archive.NewWriter(dir)

	created1 := mustTimestampMs(t, time.Date(2026, 1, 15, 10, 20, 30, 123_000_000, time.UTC))
	delivered1 := mustTimestampMs(t, time.Date(2026, 1, 15, 10, 21, 0, 0, time.UTC))
	ackUpdated1 := mustTimestampMs(t, time.Date(2026, 1, 15, 10, 22, 0, 0, time.UTC))
	revoked2 := mustTimestampMs(t, time.Date(2026, 2, 3, 8, 0, 0, 0, time.UTC))
	created2 := mustTimestampMs(t, time.Date(2026, 2, 3, 7, 59, 0, 0, time.UTC))

	thread := "thread-alpha"
	ackNote := "completed cleanly"
	idem, err := core.ParseIdempotencyKey("idem-key-1")
	if err != nil {
		t.Fatalf("ParseIdempotencyKey: %v", err)
	}
	originNode, err := core.ParseNodeId("node-west")
	if err != nil {
		t.Fatalf("ParseNodeId: %v", err)
	}
	originMsgID := mustMessageID(t, 99)
	envID, err := core.ParseEnvelopeId("01960000-0000-7000-8000-000000000001")
	if err != nil {
		t.Fatalf("ParseEnvelopeId: %v", err)
	}
	ackTimeout := uint64(120)

	// Include a >64 KiB body to prove bufio.Reader handles large NDJSON lines cleanly.
	largeBody := strings.Repeat("payload-line-", 6000)

	status1, err := core.DeliveryStatusFromParts(core.DeliveryStateDelivered, &delivered1, nil)
	if err != nil {
		t.Fatalf("DeliveryStatusFromParts(delivered): %v", err)
	}
	status2, err := core.DeliveryStatusFromParts(core.DeliveryStateRevoked, nil, &revoked2)
	if err != nil {
		t.Fatalf("DeliveryStatusFromParts(revoked): %v", err)
	}

	msg1 := core.MessageRecord{
		ID:                mustMessageID(t, 1),
		FromSession:       mustSessionID(t, "alice"),
		ToSession:         mustSessionID(t, "bob"),
		ThreadID:          &thread,
		IdempotencyKey:    &idem,
		Body:              largeBody,
		Metadata:          map[string]string{"k2": "v2", "k1": "v1"},
		Status:            status1,
		CreatedAt:         created1,
		AckState:          core.AckStateFinished,
		AckUpdatedAtMs:    &ackUpdated1,
		AckNote:           &ackNote,
		RequireAck:        true,
		AckTimeoutSeconds: &ackTimeout,
		DeliveryAttempts:  2,
		OriginNode:        &originNode,
		OriginMessageID:   &originMsgID,
		EnvelopeID:        &envID,
	}
	msg2 := core.MessageRecord{
		ID:          mustMessageID(t, 2),
		FromSession: mustSessionID(t, "bob"),
		ToSession:   mustSessionID(t, "alice"),
		Body:        "revoked message",
		Metadata:    map[string]string{},
		Status:      status2,
		CreatedAt:   created2,
		AckState:    core.AckStateUnacked,
	}

	manifests, err := w.SealMessages([]core.MessageRecord{msg2, msg1})
	if err != nil {
		t.Fatalf("SealMessages: %v", err)
	}
	if len(manifests) != 2 {
		t.Fatalf("expected 2 monthly partitions, got %d", len(manifests))
	}
	if manifests[0].Month != "2026-01" || manifests[1].Month != "2026-02" {
		t.Fatalf("unexpected partition months: %+v", manifests)
	}

	// Verify 0o700 directory and 0o600 file permissions on Unix.
	if runtime.GOOS != "windows" {
		dirInfo, err := os.Stat(dir)
		if err != nil {
			t.Fatalf("Stat(%s): %v", dir, err)
		}
		if got := dirInfo.Mode().Perm(); got != 0o700 {
			t.Fatalf("archive dir perms = %o, want 0700", got)
		}
		for _, m := range manifests {
			for _, p := range []string{archive.PartitionPath(dir, m.Month), archive.ManifestPath(dir, m.Month)} {
				fi, err := os.Stat(p)
				if err != nil {
					t.Fatalf("Stat(%s): %v", p, err)
				}
				if got := fi.Mode().Perm(); got != 0o600 {
					t.Fatalf("file %s perms = %o, want 0600", p, got)
				}
			}
		}
	}

	// Verify round-trip decoding and deterministic UUIDv7 idempotency.
	archived1, err := archive.ReadPartitionArchivedMessages(dir, "2026-01")
	if err != nil {
		t.Fatalf("ReadPartitionArchivedMessages(2026-01): %v", err)
	}
	if len(archived1) != 1 {
		t.Fatalf("expected 1 record in 2026-01, got %d", len(archived1))
	}
	rec := archived1[0]
	if rec.ArchiveSchemaVersion != 1 {
		t.Fatalf("archive_schema_version = %d, want 1", rec.ArchiveSchemaVersion)
	}
	if rec.Time != "2026-01-15T10:20:30.123000000Z" {
		t.Fatalf("time = %q, want 2026-01-15T10:20:30.123000000Z", rec.Time)
	}
	parsedUUID, err := uuid.Parse(rec.ID)
	if err != nil {
		t.Fatalf("invalid UUIDv7 %q: %v", rec.ID, err)
	}
	if parsedUUID.Version() != 7 {
		t.Fatalf("UUID version = %d, want 7", parsedUUID.Version())
	}
	if parsedUUID.Variant() != uuid.RFC4122 {
		t.Fatalf("UUID variant = %v, want RFC4122", parsedUUID.Variant())
	}

	// Re-sealing the same messages must produce byte-identical UUIDv7 IDs and partition SHA-256.
	manifestsAgain, err := w.SealMessages([]core.MessageRecord{msg1, msg2})
	if err != nil {
		t.Fatalf("second SealMessages: %v", err)
	}
	if manifestsAgain[0].SHA256 != manifests[0].SHA256 {
		t.Fatalf("non-deterministic partition SHA256: first=%s second=%s", manifests[0].SHA256, manifestsAgain[0].SHA256)
	}

	// Verify full core.MessageRecord field round-trip.
	decodedMsgs, err := archive.ReadPartitionMessages(dir, "2026-01")
	if err != nil {
		t.Fatalf("ReadPartitionMessages: %v", err)
	}
	got := decodedMsgs[0]
	if got.ID != msg1.ID || got.FromSession != msg1.FromSession || got.ToSession != msg1.ToSession {
		t.Fatalf("identity mismatch: got=%+v want=%+v", got, msg1)
	}
	if got.Body != msg1.Body {
		t.Fatalf("body mismatch: len(got)=%d len(want)=%d", len(got.Body), len(msg1.Body))
	}
	if got.ThreadID == nil || *got.ThreadID != thread {
		t.Fatalf("ThreadID mismatch: %v", got.ThreadID)
	}
	if got.IdempotencyKey == nil || *got.IdempotencyKey != idem {
		t.Fatalf("IdempotencyKey mismatch: %v", got.IdempotencyKey)
	}
	if got.AckState != core.AckStateFinished || got.AckNote == nil || *got.AckNote != ackNote {
		t.Fatalf("Ack mismatch: state=%s note=%v", got.AckState, got.AckNote)
	}
	if got.OriginNode == nil || *got.OriginNode != originNode || got.OriginMessageID == nil || *got.OriginMessageID != originMsgID || got.EnvelopeID == nil || *got.EnvelopeID != envID {
		t.Fatalf("federation fields mismatch: node=%v msg=%v env=%v", got.OriginNode, got.OriginMessageID, got.EnvelopeID)
	}
	if got.Metadata["k1"] != "v1" || got.Metadata["k2"] != "v2" {
		t.Fatalf("metadata mismatch: %+v", got.Metadata)
	}

	// Verify SHA-256 in manifest matches raw .ndjson.zst bytes on disk.
	rawPart, err := os.ReadFile(archive.PartitionPath(dir, "2026-01"))
	if err != nil {
		t.Fatalf("ReadFile partition: %v", err)
	}
	sum := sha256.Sum256(rawPart)
	if hex.EncodeToString(sum[:]) != manifests[0].SHA256 {
		t.Fatalf("manifest sha256 = %s, disk sha256 = %s", manifests[0].SHA256, hex.EncodeToString(sum[:]))
	}
	if int64(len(rawPart)) != manifests[0].CompressedBytes {
		t.Fatalf("compressed_bytes = %d, disk len = %d", manifests[0].CompressedBytes, len(rawPart))
	}
}

func TestManifestReconstructionWhenDeleted(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "archive")
	w := archive.NewWriter(dir)

	ts1 := mustTimestampMs(t, time.Date(2026, 3, 1, 12, 0, 0, 0, time.UTC))
	ts2 := mustTimestampMs(t, time.Date(2026, 3, 10, 12, 0, 0, 0, time.UTC))
	delivered, err := core.DeliveryStatusFromParts(core.DeliveryStateDelivered, &ts2, nil)
	if err != nil {
		t.Fatalf("DeliveryStatusFromParts: %v", err)
	}

	msgs := []core.MessageRecord{
		{
			ID:          mustMessageID(t, 10),
			FromSession: mustSessionID(t, "alice"),
			ToSession:   mustSessionID(t, "bob"),
			Body:        "first",
			Status:      delivered,
			CreatedAt:   ts1,
			AckState:    core.AckStateUnacked,
		},
		{
			ID:          mustMessageID(t, 25),
			FromSession: mustSessionID(t, "bob"),
			ToSession:   mustSessionID(t, "alice"),
			Body:        "second",
			Status:      delivered,
			CreatedAt:   ts2,
			AckState:    core.AckStateUnacked,
		},
	}

	origManifests, err := w.SealMessages(msgs)
	if err != nil {
		t.Fatalf("SealMessages: %v", err)
	}
	orig := origManifests[0]

	// Delete YYYY-MM.meta.json and verify transparent reconstruction via ListPartitions.
	metaPath := archive.ManifestPath(dir, "2026-03")
	if err := os.Remove(metaPath); err != nil {
		t.Fatalf("Remove(%s): %v", metaPath, err)
	}

	listed, err := archive.ListPartitions(dir)
	if err != nil {
		t.Fatalf("ListPartitions after manifest deletion: %v", err)
	}
	if len(listed) != 1 {
		t.Fatalf("expected 1 partition, got %d", len(listed))
	}
	if listed[0] != orig {
		t.Fatalf("rebuilt manifest mismatch:\ngot:  %+v\nwant: %+v", listed[0], orig)
	}

	// Verify manifest was persisted back to disk with 0o600 permissions.
	fi, err := os.Stat(metaPath)
	if err != nil {
		t.Fatalf("expected rebuilt manifest to be persisted at %s: %v", metaPath, err)
	}
	if runtime.GOOS != "windows" && fi.Mode().Perm() != 0o600 {
		t.Fatalf("rebuilt manifest perms = %o, want 0600", fi.Mode().Perm())
	}
}

func TestDeduplicatedAppendToExistingMonth(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "archive")
	w := archive.NewWriter(dir)

	makeMsg := func(id int64, day int, body string) core.MessageRecord {
		ts := mustTimestampMs(t, time.Date(2026, 4, day, 9, 0, 0, 0, time.UTC))
		status, err := core.DeliveryStatusFromParts(core.DeliveryStateDelivered, &ts, nil)
		if err != nil {
			t.Fatalf("DeliveryStatusFromParts: %v", err)
		}
		return core.MessageRecord{
			ID:          mustMessageID(t, id),
			FromSession: mustSessionID(t, "alice"),
			ToSession:   mustSessionID(t, "bob"),
			Body:        body,
			Status:      status,
			CreatedAt:   ts,
			AckState:    core.AckStateUnacked,
		}
	}

	// Batch 1: IDs 10, 30
	if _, err := w.SealMessages([]core.MessageRecord{
		makeMsg(30, 12, "msg-30"),
		makeMsg(10, 5, "msg-10"),
	}); err != nil {
		t.Fatalf("SealMessages batch 1: %v", err)
	}

	// Batch 2: overlapping ID 10, earlier ID 5, middle ID 20, later ID 40, plus duplicate ID 20.
	manifests, err := w.SealMessages([]core.MessageRecord{
		makeMsg(40, 20, "msg-40"),
		makeMsg(20, 8, "msg-20"),
		makeMsg(10, 5, "msg-10"),
		makeMsg(5, 2, "msg-5"),
		makeMsg(20, 8, "msg-20"),
	})
	if err != nil {
		t.Fatalf("SealMessages batch 2: %v", err)
	}
	if len(manifests) != 1 {
		t.Fatalf("expected 1 manifest, got %d", len(manifests))
	}
	m := manifests[0]
	if m.MessageCount != 5 || m.MinID != 5 || m.MaxID != 40 {
		t.Fatalf("unexpected merged manifest: %+v", m)
	}

	msgs, err := archive.ReadPartitionMessages(dir, "2026-04")
	if err != nil {
		t.Fatalf("ReadPartitionMessages: %v", err)
	}
	wantIDs := []int64{5, 10, 20, 30, 40}
	if len(msgs) != len(wantIDs) {
		t.Fatalf("expected %d messages, got %d", len(wantIDs), len(msgs))
	}
	for i, wantID := range wantIDs {
		if msgs[i].ID.Int64() != wantID {
			t.Fatalf("msgs[%d].ID = %d, want %d", i, msgs[i].ID.Int64(), wantID)
		}
	}
}

func TestSweeperCrashBetweenPhase1AndPhase2Recovery(t *testing.T) {
	tmp := t.TempDir()
	dbPath := filepath.Join(tmp, "broker.bbolt")
	archiveDir := filepath.Join(tmp, "archive")

	store, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = store.Close() }()

	baseTime := time.Date(2026, 5, 1, 10, 0, 0, 0, time.UTC)
	alice := mustRegister(t, store, "alice", mustTimestampMs(t, baseTime))
	bob := mustRegister(t, store, "bob", mustTimestampMs(t, baseTime))

	// Send 3 old delivered messages (eligible) and 1 pending message (ineligible).
	oldTime := baseTime
	for i := 0; i < 3; i++ {
		ts := mustTimestampMs(t, oldTime.Add(time.Duration(i)*time.Minute))
		if _, err := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        "old terminal message",
			Now:         ts,
		}); err != nil {
			t.Fatalf("SendMessage(%d): %v", i, err)
		}
	}
	// Deliver all 3 old messages to bob so they become terminal.
	drained, err := store.DrainUnread(bob, mustTimestampMs(t, oldTime.Add(10*time.Minute)), core.RedeliveryPolicy{})
	if err != nil {
		t.Fatalf("DrainUnread: %v", err)
	}
	if len(drained) != 3 {
		t.Fatalf("expected 3 drained messages, got %d", len(drained))
	}

	// Send 1 pending message that must never be archived.
	pendingStored, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "still pending",
		Now:         mustTimestampMs(t, oldTime.Add(20*time.Minute)),
	})
	if err != nil {
		t.Fatalf("SendMessage(pending): %v", err)
	}

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            24 * time.Hour,
		MaxAge:            7 * 24 * time.Hour,
		MaxActiveBytes:    64 << 20,
		MaxActiveMessages: 50000,
		TargetRatio:       0.8,
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}

	sweepNow := baseTime.Add(30 * 24 * time.Hour)
	errCrash := errors.New("simulated crash between phase 1 and phase 2")
	var phase1ManifestSHA string

	// Run 1: crash right after Phase 1 seals and fsyncs partitions.
	crashingSweeper, err := archive.NewSweeper(archive.SweeperOptions{
		Store:                  store,
		ArchiveDir:             archiveDir,
		Policy:                 policy,
		CompactAfterArchive:    false,
		CompactMinReclaimRatio: 0.25,
		Now:                    func() time.Time { return sweepNow },
		AfterPhase1Hook: func(_ []core.MessageRecord, manifests []archive.PartitionManifest) error {
			if len(manifests) != 1 {
				t.Fatalf("expected 1 manifest in hook, got %d", len(manifests))
			}
			phase1ManifestSHA = manifests[0].SHA256
			return errCrash
		},
	})
	if err != nil {
		t.Fatalf("NewSweeper(crashing): %v", err)
	}

	res1, err := crashingSweeper.Sweep()
	if !errors.Is(err, errCrash) {
		t.Fatalf("expected errCrash, got %v", err)
	}
	if res1.ArchivedCount != 3 || res1.DeletedCount != 0 {
		t.Fatalf("unexpected crash sweep result: archived=%d deleted=%d", res1.ArchivedCount, res1.DeletedCount)
	}

	// Zero lost messages: all 4 messages are still present in BboltStore after the crash.
	if got := len(store.State().Messages); got != 4 {
		t.Fatalf("expected all 4 messages still in bbolt after Phase 1 crash, got %d", got)
	}

	// Run 2: recovery sweep deduplicates already-sealed IDs idempotently and removes them from bbolt.
	recoverySweeper, err := archive.NewSweeper(archive.SweeperOptions{
		Store:                  store,
		ArchiveDir:             archiveDir,
		Policy:                 policy,
		CompactAfterArchive:    false,
		CompactMinReclaimRatio: 0.25,
		Now:                    func() time.Time { return sweepNow },
	})
	if err != nil {
		t.Fatalf("NewSweeper(recovery): %v", err)
	}

	res2, err := recoverySweeper.Sweep()
	if err != nil {
		t.Fatalf("recovery Sweep: %v", err)
	}
	if res2.ArchivedCount != 3 || res2.DeletedCount != 3 {
		t.Fatalf("unexpected recovery result: archived=%d deleted=%d", res2.ArchivedCount, res2.DeletedCount)
	}
	if len(res2.PartitionsUpdated) != 1 || res2.PartitionsUpdated[0].SHA256 != phase1ManifestSHA {
		t.Fatalf("recovery partition SHA256 drifted: got=%+v want=%s", res2.PartitionsUpdated, phase1ManifestSHA)
	}

	// Verify archive has exactly 3 unique messages (zero duplicates).
	archivedMsgs, err := archive.ReadPartitionMessages(archiveDir, "2026-05")
	if err != nil {
		t.Fatalf("ReadPartitionMessages: %v", err)
	}
	if len(archivedMsgs) != 3 {
		t.Fatalf("expected 3 archived messages, got %d", len(archivedMsgs))
	}

	// Verify only the pending message remains in BboltStore.
	remaining := store.State().Messages
	if len(remaining) != 1 {
		t.Fatalf("expected 1 remaining active message, got %d", len(remaining))
	}
	if _, ok := remaining[pendingStored.Message.ID]; !ok {
		t.Fatalf("pending message %s was unexpectedly deleted", pendingStored.Message.ID)
	}

	// Verify meta.next_message_id monotonicity across close + reopen.
	if err := store.Close(); err != nil {
		t.Fatalf("store.Close: %v", err)
	}
	reopened, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open(reopen): %v", err)
	}
	defer func() { _ = reopened.Close() }()

	afterReopen, err := reopened.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "post-archive message",
		Now:         mustTimestampMs(t, sweepNow),
	})
	if err != nil {
		t.Fatalf("SendMessage after reopen: %v", err)
	}
	if afterReopen.Message.ID.Int64() <= pendingStored.Message.ID.Int64() {
		t.Fatalf("next_message_id regressed: got %d, want > %d", afterReopen.Message.ID.Int64(), pendingStored.Message.ID.Int64())
	}
}

func TestSweeperCompactsBboltFileSizeAfterArchival(t *testing.T) {
	tmp := t.TempDir()
	dbPath := filepath.Join(tmp, "broker.bbolt")
	archiveDir := filepath.Join(tmp, "archive")

	store, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = store.Close() }()

	baseTime := time.Date(2026, 6, 1, 0, 0, 0, 0, time.UTC)
	alice := mustRegister(t, store, "alice", mustTimestampMs(t, baseTime))
	bob := mustRegister(t, store, "bob", mustTimestampMs(t, baseTime))

	// Write 64 large messages (~8 KiB each => >512 KiB in bbolt) and deliver them.
	largePayload := strings.Repeat("compressible-broker-message-body-", 250)
	for i := 0; i < 64; i++ {
		if _, err := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        largePayload,
			Now:         mustTimestampMs(t, baseTime.Add(time.Duration(i)*time.Second)),
		}); err != nil {
			t.Fatalf("SendMessage(%d): %v", i, err)
		}
	}
	if _, err := store.DrainUnread(bob, mustTimestampMs(t, baseTime.Add(5*time.Minute)), core.RedeliveryPolicy{}); err != nil {
		t.Fatalf("DrainUnread: %v", err)
	}

	// Keep 1 active pending message.
	activeMsg, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "active pending",
		Now:         mustTimestampMs(t, baseTime.Add(10*time.Minute)),
	})
	if err != nil {
		t.Fatalf("SendMessage(active): %v", err)
	}

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            1 * time.Hour,
		MaxAge:            24 * time.Hour,
		MaxActiveBytes:    64 << 20,
		MaxActiveMessages: 50000,
		TargetRatio:       0.8,
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}

	sweeper, err := archive.NewSweeper(archive.SweeperOptions{
		Store:                  store,
		ArchiveDir:             archiveDir,
		Policy:                 policy,
		CompactAfterArchive:    true,
		CompactMinReclaimRatio: 0.25,
		Now:                    func() time.Time { return baseTime.Add(48 * time.Hour) },
	})
	if err != nil {
		t.Fatalf("NewSweeper: %v", err)
	}

	res, err := sweeper.Sweep()
	if err != nil {
		t.Fatalf("Sweep: %v", err)
	}
	if res.ArchivedCount != 64 || res.DeletedCount != 64 {
		t.Fatalf("expected 64 archived/deleted, got archived=%d deleted=%d", res.ArchivedCount, res.DeletedCount)
	}
	if !res.Compacted {
		t.Fatalf("expected Compacted=true (reclaimRatio=%v, before=%d)", res.ReclaimRatio, res.ActiveBytesBefore)
	}
	if res.ActiveBytesAfter >= res.ActiveBytesBefore {
		t.Fatalf("expected bbolt file size to shrink after Compact: before=%d after=%d", res.ActiveBytesBefore, res.ActiveBytesAfter)
	}

	// Active pending message survived compaction intact.
	state := store.State()
	if len(state.Messages) != 1 {
		t.Fatalf("expected 1 active message after compact, got %d", len(state.Messages))
	}
	if state.Messages[activeMsg.Message.ID].Body != "active pending" {
		t.Fatalf("active message body corrupted after compact")
	}

	// Verify archive compressed size is dramatically smaller than uncompressed size.
	manifests, err := archive.ListPartitions(archiveDir)
	if err != nil {
		t.Fatalf("ListPartitions: %v", err)
	}
	if len(manifests) != 1 || manifests[0].MessageCount != 64 {
		t.Fatalf("unexpected manifests: %+v", manifests)
	}
	if manifests[0].CompressedBytes >= manifests[0].UncompressedBytes {
		t.Fatalf("expected zstd compression: compressed=%d uncompressed=%d", manifests[0].CompressedBytes, manifests[0].UncompressedBytes)
	}
}

func TestListPartitionsGracefullyHandlesMissingDir(t *testing.T) {
	missingDir := filepath.Join(t.TempDir(), "does-not-exist")
	manifests, err := archive.ListPartitions(missingDir)
	if err != nil {
		t.Fatalf("ListPartitions(missing): %v", err)
	}
	if len(manifests) != 0 {
		t.Fatalf("expected empty slice, got %d", len(manifests))
	}

	err = archive.ReadPartition(missingDir, "2026-01", func(archive.ArchivedMessage) error {
		return nil
	})
	if !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("expected os.ErrNotExist, got %v", err)
	}
}

func TestSweeperConcurrentPostDeliveryAckAndResolvedOutboundSafety(t *testing.T) {
	tmp := t.TempDir()
	dbPath := filepath.Join(tmp, "broker.bbolt")
	archiveDir := filepath.Join(tmp, "archive")

	store, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = store.Close() }()

	baseTime := time.Date(2026, 7, 1, 10, 0, 0, 0, time.UTC)
	alice := mustRegister(t, store, "alice", mustTimestampMs(t, baseTime))
	bob := mustRegister(t, store, "bob", mustTimestampMs(t, baseTime))

	sendMsg := func(offset time.Duration, body string) core.MessageId {
		stored, sendErr := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        body,
			Now:         mustTimestampMs(t, baseTime.Add(offset)),
		})
		if sendErr != nil {
			t.Fatalf("SendMessage(%s): %v", body, sendErr)
		}
		return stored.Message.ID
	}

	msgUnchanged := sendMsg(1*time.Minute, "unchanged")
	msgAckFinished := sendMsg(2*time.Minute, "ack-finished-during-sweep")
	msgAckStarted := sendMsg(3*time.Minute, "ack-started-during-sweep")
	msgResolved := sendMsg(4*time.Minute, "resolved-outbound-during-sweep")

	// Mark msgResolved as surfaced before delivery so ClaimResolvedOutboundUnreads can later update it.
	surfaced, err := store.MarkOutboundUnreadSurfaced(alice, []core.MessageId{msgResolved}, mustTimestampMs(t, baseTime.Add(5*time.Minute)))
	if err != nil || surfaced != 1 {
		t.Fatalf("MarkOutboundUnreadSurfaced: surfaced=%d err=%v", surfaced, err)
	}

	if _, err := store.DrainUnread(bob, mustTimestampMs(t, baseTime.Add(10*time.Minute)), core.DisabledRedeliveryPolicy()); err != nil {
		t.Fatalf("DrainUnread: %v", err)
	}

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            1 * time.Hour,
		MaxAge:            24 * time.Hour,
		MaxActiveBytes:    64 << 20,
		MaxActiveMessages: 50000,
		TargetRatio:       0.8,
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}

	sweepNow := baseTime.Add(48 * time.Hour)
	finishedNote := "ack-during-sweep"
	startedNote := "working-on-it"

	// Sweep 1: inject concurrent post-delivery acks and ClaimResolvedOutboundUnreads between
	// Phase 1 (archive seal) and Phase 2 (atomic compare-and-delete).
	sweeper1, err := archive.NewSweeper(archive.SweeperOptions{
		Store:      store,
		ArchiveDir: archiveDir,
		Policy:     policy,
		Now:        func() time.Time { return sweepNow },
		AfterPhase1Hook: func(_ []core.MessageRecord, _ []archive.PartitionManifest) error {
			if _, ackErr := store.AckMessage(core.AckMessageInput{
				CallerSession: bob,
				MessageID:     msgAckFinished,
				Status:        core.AckStatusFinished,
				Note:          &finishedNote,
				Now:           mustTimestampMs(t, sweepNow),
			}); ackErr != nil {
				return ackErr
			}
			if _, ackErr := store.AckMessage(core.AckMessageInput{
				CallerSession: bob,
				MessageID:     msgAckStarted,
				Status:        core.AckStatusStarted,
				Note:          &startedNote,
				Now:           mustTimestampMs(t, sweepNow.Add(time.Second)),
			}); ackErr != nil {
				return ackErr
			}
			resolved, resErr := store.ClaimResolvedOutboundUnreads(alice, mustTimestampMs(t, sweepNow.Add(2*time.Second)))
			if resErr != nil {
				return resErr
			}
			if len(resolved) != 1 || resolved[0].MessageID != msgResolved {
				t.Errorf("unexpected ClaimResolvedOutboundUnreads result: %+v", resolved)
			}
			return nil
		},
	})
	if err != nil {
		t.Fatalf("NewSweeper(1): %v", err)
	}

	res1, err := sweeper1.Sweep()
	if err != nil {
		t.Fatalf("Sweep 1: %v", err)
	}
	if res1.DeletedCount != 1 || res1.SkippedCount != 3 {
		t.Fatalf("Sweep 1: deleted=%d skipped=%d, want deleted=1 skipped=3", res1.DeletedCount, res1.SkippedCount)
	}

	// Only msgUnchanged should be deleted; all 3 concurrently mutated records must remain intact in active bbolt.
	stateAfter1 := store.State().Messages
	if _, exists := stateAfter1[msgUnchanged]; exists {
		t.Fatalf("expected msgUnchanged to be deleted from active bbolt")
	}
	if rec, ok := stateAfter1[msgAckFinished]; !ok || rec.AckState != core.AckStateFinished || rec.AckNote == nil || *rec.AckNote != finishedNote {
		t.Fatalf("concurrent finished ack was lost or corrupted: %+v", rec)
	}
	if rec, ok := stateAfter1[msgAckStarted]; !ok || rec.AckState != core.AckStateStarted || rec.AckNote == nil || *rec.AckNote != startedNote {
		t.Fatalf("concurrent started ack was lost or corrupted: %+v", rec)
	}
	if rec, ok := stateAfter1[msgResolved]; !ok || rec.UnreadResolvedNotifiedAt == nil {
		t.Fatalf("concurrent resolved_outbound update was lost: %+v", rec)
	}

	// Sweep 2: re-seals updated msgAckFinished and msgResolved (overwriting stale copies in archive)
	// while keeping in-progress msgAckStarted active because it is non-terminal.
	sweeper2, err := archive.NewSweeper(archive.SweeperOptions{
		Store:      store,
		ArchiveDir: archiveDir,
		Policy:     policy,
		Now:        func() time.Time { return sweepNow.Add(time.Minute) },
	})
	if err != nil {
		t.Fatalf("NewSweeper(2): %v", err)
	}
	res2, err := sweeper2.Sweep()
	if err != nil {
		t.Fatalf("Sweep 2: %v", err)
	}
	if res2.DeletedCount != 2 || res2.SkippedCount != 0 {
		t.Fatalf("Sweep 2: deleted=%d skipped=%d, want deleted=2 skipped=0", res2.DeletedCount, res2.SkippedCount)
	}

	// Verify msgAckStarted stayed active while msgAckFinished and msgResolved were updated in archive.
	stateAfter2 := store.State().Messages
	if len(stateAfter2) != 1 {
		t.Fatalf("expected only msgAckStarted remaining active, got %d messages", len(stateAfter2))
	}
	if _, ok := stateAfter2[msgAckStarted]; !ok {
		t.Fatalf("expected msgAckStarted to remain active while in-progress")
	}

	archivedMsgs, err := archive.ReadPartitionMessages(archiveDir, "2026-07")
	if err != nil {
		t.Fatalf("ReadPartitionMessages: %v", err)
	}
	byID := make(map[core.MessageId]core.MessageRecord, len(archivedMsgs))
	for _, m := range archivedMsgs {
		byID[m.ID] = m
	}
	if got := byID[msgAckFinished]; got.AckState != core.AckStateFinished || got.AckNote == nil || *got.AckNote != finishedNote {
		t.Fatalf("archive did not overwrite stale msgAckFinished copy: %+v", got)
	}
	if got := byID[msgResolved]; got.UnreadResolvedNotifiedAt == nil {
		t.Fatalf("archive did not overwrite stale msgResolved copy: %+v", got)
	}

	// Once bob completes msgAckStarted, Sweep 3 archives the final finished state cleanly.
	doneNote := "finished-now"
	if _, err := store.AckMessage(core.AckMessageInput{
		CallerSession: bob,
		MessageID:     msgAckStarted,
		Status:        core.AckStatusFinished,
		Note:          &doneNote,
		Now:           mustTimestampMs(t, sweepNow.Add(2*time.Minute)),
	}); err != nil {
		t.Fatalf("AckMessage(finish started): %v", err)
	}
	res3, err := sweeper2.Sweep()
	if err != nil {
		t.Fatalf("Sweep 3: %v", err)
	}
	if res3.DeletedCount != 1 {
		t.Fatalf("Sweep 3: deleted=%d, want 1", res3.DeletedCount)
	}
	if len(store.State().Messages) != 0 {
		t.Fatalf("expected 0 active messages after Sweep 3, got %d", len(store.State().Messages))
	}
	finalArchived, err := archive.ReadPartitionMessages(archiveDir, "2026-07")
	if err != nil {
		t.Fatalf("ReadPartitionMessages(final): %v", err)
	}
	if len(finalArchived) != 4 {
		t.Fatalf("expected 4 archived messages, got %d", len(finalArchived))
	}
	for _, m := range finalArchived {
		if m.ID == msgAckStarted && (m.AckState != core.AckStateFinished || m.AckNote == nil || *m.AckNote != doneNote) {
			t.Fatalf("expected archived msgAckStarted finished with note %q, got %+v", doneNote, m)
		}
	}
}

func TestSweeperAndConcurrentAcksRaceNoLostAcks(t *testing.T) {
	tmp := t.TempDir()
	store, err := bbolt.Open(filepath.Join(tmp, "broker.bbolt"), nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = store.Close() }()

	archiveDir := filepath.Join(tmp, "archive")
	baseTime := time.Date(2026, 8, 1, 0, 0, 0, 0, time.UTC)
	alice := mustRegister(t, store, "alice", mustTimestampMs(t, baseTime))
	bob := mustRegister(t, store, "bob", mustTimestampMs(t, baseTime))

	const totalMsgs = 40
	ids := make([]core.MessageId, 0, totalMsgs)
	for i := 0; i < totalMsgs; i++ {
		stored, sendErr := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        "race-msg",
			Now:         mustTimestampMs(t, baseTime.Add(time.Duration(i)*time.Second)),
		})
		if sendErr != nil {
			t.Fatalf("SendMessage(%d): %v", i, sendErr)
		}
		ids = append(ids, stored.Message.ID)
	}
	if _, err := store.DrainUnread(bob, mustTimestampMs(t, baseTime.Add(time.Minute)), core.DisabledRedeliveryPolicy()); err != nil {
		t.Fatalf("DrainUnread: %v", err)
	}

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            1 * time.Hour,
		MaxAge:            24 * time.Hour,
		MaxActiveBytes:    64 << 20,
		MaxActiveMessages: 50000,
		TargetRatio:       0.8,
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}
	sweepNow := baseTime.Add(48 * time.Hour)
	sweeper, err := archive.NewSweeper(archive.SweeperOptions{
		Store:      store,
		ArchiveDir: archiveDir,
		Policy:     policy,
		Now:        func() time.Time { return sweepNow },
	})
	if err != nil {
		t.Fatalf("NewSweeper: %v", err)
	}

	var ackedMu sync.Mutex
	ackedIDs := make(map[core.MessageId]struct{})
	var wg sync.WaitGroup
	wg.Add(2)

	go func() {
		defer wg.Done()
		for _, id := range ids {
			note := "acked-in-race"
			if _, ackErr := store.AckMessage(core.AckMessageInput{
				CallerSession: bob,
				MessageID:     id,
				Status:        core.AckStatusFinished,
				Note:          &note,
				Now:           mustTimestampMs(t, sweepNow),
			}); ackErr == nil {
				ackedMu.Lock()
				ackedIDs[id] = struct{}{}
				ackedMu.Unlock()
			}
		}
	}()

	go func() {
		defer wg.Done()
		for i := 0; i < 6; i++ {
			if _, sweepErr := sweeper.Sweep(); sweepErr != nil {
				t.Errorf("concurrent Sweep(%d): %v", i, sweepErr)
				return
			}
		}
	}()

	wg.Wait()

	// Final quiescent sweep ensures any skipped concurrently-acked messages are cleanly re-sealed.
	if _, err := sweeper.Sweep(); err != nil {
		t.Fatalf("final Sweep: %v", err)
	}
	if len(store.State().Messages) != 0 {
		t.Fatalf("expected 0 active messages after final sweep, got %d", len(store.State().Messages))
	}

	archived, err := archive.ReadPartitionMessages(archiveDir, "2026-08")
	if err != nil {
		t.Fatalf("ReadPartitionMessages: %v", err)
	}
	byID := make(map[core.MessageId]core.MessageRecord, len(archived))
	for _, m := range archived {
		byID[m.ID] = m
	}
	if len(byID) != totalMsgs {
		t.Fatalf("expected %d archived messages, got %d", totalMsgs, len(byID))
	}
	for id := range ackedIDs {
		got, ok := byID[id]
		if !ok {
			t.Fatalf("acked message %s missing from archive", id)
		}
		if got.AckState != core.AckStateFinished || got.AckNote == nil || *got.AckNote != "acked-in-race" {
			t.Fatalf("acked message %s lost ack update in archive: %+v", id, got)
		}
	}
}

func TestStaleManifestCrashRecoveryRebuildsAndFindsNewMessages(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "archive")
	w := archive.NewWriter(dir)

	makeMsg := func(id int64, day int, body string) core.MessageRecord {
		ts := mustTimestampMs(t, time.Date(2026, 9, day, 12, 0, 0, 0, time.UTC))
		status := core.DeliveredStatus(ts)
		return core.MessageRecord{
			ID:          mustMessageID(t, id),
			FromSession: mustSessionID(t, "alice"),
			ToSession:   mustSessionID(t, "bob"),
			Body:        body,
			Status:      status,
			CreatedAt:   ts,
			AckState:    core.AckStateUnacked,
		}
	}

	// Seal batch 1 (IDs 10, 20) and snapshot its .meta.json bytes.
	if _, err := w.SealMessages([]core.MessageRecord{
		makeMsg(10, 1, "first"),
		makeMsg(20, 2, "second"),
	}); err != nil {
		t.Fatalf("SealMessages batch 1: %v", err)
	}
	metaPath := archive.ManifestPath(dir, "2026-09")
	staleMetaBytes, err := os.ReadFile(metaPath)
	if err != nil {
		t.Fatalf("ReadFile stale manifest: %v", err)
	}

	// Seal batch 2 (IDs 30, 40) so 2026-09.ndjson.zst grows on disk.
	freshManifests, err := w.SealMessages([]core.MessageRecord{
		makeMsg(30, 10, "third-message-with-distinct-payload"),
		makeMsg(40, 15, "fourth-message-with-distinct-payload"),
	})
	if err != nil {
		t.Fatalf("SealMessages batch 2: %v", err)
	}
	want := freshManifests[0]

	// Simulate crash between os.Rename(partTmp, partPath) and os.Rename(metaTmp, metaPath):
	// disk has new 2026-09.ndjson.zst alongside stale batch-1 2026-09.meta.json.
	if err := os.WriteFile(metaPath, staleMetaBytes, 0o600); err != nil {
		t.Fatalf("restore stale manifest: %v", err)
	}

	rebuilt, err := archive.ReadManifest(dir, "2026-09")
	if err != nil {
		t.Fatalf("ReadManifest(stale): %v", err)
	}
	if rebuilt != want {
		t.Fatalf("rebuilt manifest mismatch:\n got: %+v\nwant: %+v", rebuilt, want)
	}

	// Also verify corrupt/truncated .meta.json triggers clean automatic rebuild.
	if err := os.WriteFile(metaPath, []byte("{corrupt"), 0o600); err != nil {
		t.Fatalf("write corrupt manifest: %v", err)
	}
	rebuiltCorrupt, err := archive.ReadManifest(dir, "2026-09")
	if err != nil {
		t.Fatalf("ReadManifest(corrupt): %v", err)
	}
	if rebuiltCorrupt != want {
		t.Fatalf("rebuilt manifest after corruption mismatch:\n got: %+v\nwant: %+v", rebuiltCorrupt, want)
	}

	// Verify the healed manifest was persisted back to disk.
	listed, err := archive.ListPartitions(dir)
	if err != nil || len(listed) != 1 || listed[0] != want {
		t.Fatalf("ListPartitions after heal: listed=%+v err=%v want=%+v", listed, err, want)
	}
}

func TestParallelArchiveTempFileIsolation(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "archive")

	// 1. Concurrent WriteManifestAtomic and ReadManifest rebuilds on the SAME month
	// must never collide on hardcoded .tmp paths.
	w := archive.NewWriter(dir)
	ts := mustTimestampMs(t, time.Date(2026, 10, 5, 12, 0, 0, 0, time.UTC))
	manifests, err := w.SealMessages([]core.MessageRecord{{
		ID:          mustMessageID(t, 1),
		FromSession: mustSessionID(t, "alice"),
		ToSession:   mustSessionID(t, "bob"),
		Body:        "parallel-manifest-test",
		Status:      core.DeliveredStatus(ts),
		CreatedAt:   ts,
		AckState:    core.AckStateUnacked,
	}})
	if err != nil {
		t.Fatalf("initial SealMessages: %v", err)
	}
	wantManifest := manifests[0]
	if err := os.Remove(archive.ManifestPath(dir, "2026-10")); err != nil {
		t.Fatalf("Remove manifest: %v", err)
	}

	const workers = 16
	errCh := make(chan error, workers*2)
	var wg sync.WaitGroup
	for i := 0; i < workers; i++ {
		wg.Add(1)
		go func(idx int) {
			defer wg.Done()
			if idx%2 == 0 {
				if writeErr := archive.WriteManifestAtomic(dir, wantManifest); writeErr != nil {
					errCh <- writeErr
				}
				return
			}
			got, readErr := archive.ReadManifest(dir, "2026-10")
			if readErr != nil {
				errCh <- readErr
				return
			}
			if got != wantManifest {
				errCh <- errors.New("concurrent ReadManifest returned mismatched manifest")
			}
		}(i)
	}

	// 2. Concurrent separate Writers sealing distinct monthly partitions in parallel.
	for m := 1; m <= 6; m++ {
		wg.Add(1)
		go func(monthNum int) {
			defer wg.Done()
			mts := mustTimestampMs(t, time.Date(2025, time.Month(monthNum), 10, 0, 0, 0, 0, time.UTC))
			writer := archive.NewWriter(dir)
			if _, sealErr := writer.SealMessages([]core.MessageRecord{{
				ID:          mustMessageID(t, int64(100+monthNum)),
				FromSession: mustSessionID(t, "alice"),
				ToSession:   mustSessionID(t, "bob"),
				Body:        "parallel-writer-month",
				Status:      core.DeliveredStatus(mts),
				CreatedAt:   mts,
				AckState:    core.AckStateUnacked,
			}}); sealErr != nil {
				errCh <- sealErr
			}
		}(m)
	}

	wg.Wait()
	close(errCh)
	for e := range errCh {
		t.Fatalf("parallel archive temp-file error: %v", e)
	}

	// Verify zero stray .tmp files remain in archive directory.
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("ReadDir: %v", err)
	}
	for _, entry := range entries {
		if strings.HasSuffix(entry.Name(), ".tmp") {
			t.Fatalf("stray temp file left in archive dir: %s", entry.Name())
		}
	}
}

func TestSweeperWatermarkUsesLogicalPayloadBytesNotFreelistBloat(t *testing.T) {
	tmp := t.TempDir()
	dbPath := filepath.Join(tmp, "broker.bbolt")
	archiveDir := filepath.Join(tmp, "archive")

	store, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = store.Close() }()

	baseTime := time.Date(2026, 11, 1, 0, 0, 0, 0, time.UTC)
	alice := mustRegister(t, store, "alice", mustTimestampMs(t, baseTime))
	bob := mustRegister(t, store, "bob", mustTimestampMs(t, baseTime))

	// Inflate bbolt on-disk file size (>512 KiB) and then archive/delete without compacting
	// so the file retains >512 KiB of freelist pages while logical active payload is 0.
	largeBody := strings.Repeat("freelist-bloat-payload-", 360)
	for i := 0; i < 64; i++ {
		if _, err := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        largeBody,
			Now:         mustTimestampMs(t, baseTime.Add(time.Duration(i)*time.Second)),
		}); err != nil {
			t.Fatalf("SendMessage(bloat %d): %v", i, err)
		}
	}
	if _, err := store.DrainUnread(bob, mustTimestampMs(t, baseTime.Add(5*time.Minute)), core.DisabledRedeliveryPolicy()); err != nil {
		t.Fatalf("DrainUnread(bloat): %v", err)
	}

	purgePolicy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            1 * time.Hour,
		MaxAge:            24 * time.Hour,
		MaxActiveBytes:    64 << 20,
		MaxActiveMessages: 50000,
		TargetRatio:       0.8,
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy(purge): %v", err)
	}
	purgeSweeper, err := archive.NewSweeper(archive.SweeperOptions{
		Store:               store,
		ArchiveDir:          archiveDir,
		Policy:              purgePolicy,
		CompactAfterArchive: false,
		Now:                 func() time.Time { return baseTime.Add(48 * time.Hour) },
	})
	if err != nil {
		t.Fatalf("NewSweeper(purge): %v", err)
	}
	purgeRes, err := purgeSweeper.Sweep()
	if err != nil || purgeRes.DeletedCount != 64 {
		t.Fatalf("initial purge sweep: res=%+v err=%v", purgeRes, err)
	}
	bloatedFileSize, err := store.FileSize()
	if err != nil {
		t.Fatalf("FileSize: %v", err)
	}
	if bloatedFileSize < 256<<10 {
		t.Fatalf("expected bloated bbolt file >= 256 KiB, got %d", bloatedFileSize)
	}

	// Insert 3 small delivered messages (~1 KiB total logical payload) that are >= MinAge (1h)
	// but < MaxAge (30d). Because MaxActiveBytes is 10 KiB (far below the >512 KiB file size,
	// yet well above ~1 KiB logical payload), zero messages should be archived.
	recentTime := baseTime.Add(49 * time.Hour)
	for i := 0; i < 3; i++ {
		if _, err := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        "small-active-msg",
			Now:         mustTimestampMs(t, recentTime.Add(time.Duration(i)*time.Minute)),
		}); err != nil {
			t.Fatalf("SendMessage(small %d): %v", i, err)
		}
	}
	if _, err := store.DrainUnread(bob, mustTimestampMs(t, recentTime.Add(10*time.Minute)), core.DisabledRedeliveryPolicy()); err != nil {
		t.Fatalf("DrainUnread(small): %v", err)
	}

	watermarkPolicy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            1 * time.Hour,
		MaxAge:            30 * 24 * time.Hour,
		MaxActiveBytes:    10_000,
		MaxActiveMessages: 50000,
		TargetRatio:       0.5, // target = 5,000 logical bytes
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy(watermark): %v", err)
	}
	watermarkSweeper, err := archive.NewSweeper(archive.SweeperOptions{
		Store:               store,
		ArchiveDir:          archiveDir,
		Policy:              watermarkPolicy,
		CompactAfterArchive: false,
		Now:                 func() time.Time { return recentTime.Add(24 * time.Hour) },
	})
	if err != nil {
		t.Fatalf("NewSweeper(watermark): %v", err)
	}

	resNoPressure, err := watermarkSweeper.Sweep()
	if err != nil {
		t.Fatalf("Sweep(under logical watermark): %v", err)
	}
	if resNoPressure.ArchivedCount != 0 || resNoPressure.DeletedCount != 0 {
		t.Fatalf("freelist bloat falsely triggered archival: archived=%d deleted=%d fileSize=%d",
			resNoPressure.ArchivedCount, resNoPressure.DeletedCount, bloatedFileSize)
	}
	if got := len(store.State().Messages); got != 3 {
		t.Fatalf("expected all 3 small messages retained, got %d", got)
	}

	// Now push logical payload genuinely above 10,000 bytes (4 x ~3,500 B => ~15 KiB)
	// and verify the sweeper drains only until logical remaining bytes <= 5,000, keeping
	// the newest active messages intact.
	mediumBody := strings.Repeat("x", 3200)
	for i := 0; i < 4; i++ {
		if _, err := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        mediumBody,
			Now:         mustTimestampMs(t, recentTime.Add(time.Duration(20+i)*time.Minute)),
		}); err != nil {
			t.Fatalf("SendMessage(medium %d): %v", i, err)
		}
	}
	if _, err := store.DrainUnread(bob, mustTimestampMs(t, recentTime.Add(30*time.Minute)), core.DisabledRedeliveryPolicy()); err != nil {
		t.Fatalf("DrainUnread(medium): %v", err)
	}

	resPressured, err := watermarkSweeper.Sweep()
	if err != nil {
		t.Fatalf("Sweep(over logical watermark): %v", err)
	}
	if resPressured.DeletedCount == 0 {
		t.Fatalf("expected logical byte pressure to archive oldest messages")
	}
	if resPressured.Plan.RemainingBytes > 5_000 {
		t.Fatalf("expected logical remaining bytes <= 5000, got %d", resPressured.Plan.RemainingBytes)
	}
	if got := len(store.State().Messages); got == 0 {
		t.Fatalf("expected newest active messages below target_ratio to remain in bbolt, got 0")
	}
}
