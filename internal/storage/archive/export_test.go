package archive_test

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/retention"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

func seedArchivePartitions(t *testing.T) (string, string) {
	t.Helper()
	dir := filepath.Join(t.TempDir(), "archive")
	w := archive.NewWriter(dir)

	secretCanary := "super-secret-canary-token-9f8e7d6c"
	tJan1 := mustTimestampMs(t, time.Date(2026, 1, 10, 12, 0, 0, 0, time.UTC))
	tJan2 := mustTimestampMs(t, time.Date(2026, 1, 5, 8, 30, 0, 0, time.UTC)) // Earlier timestamp, higher ID -> tests (CreatedAt ASC, MessageId ASC)
	tFeb1 := mustTimestampMs(t, time.Date(2026, 2, 14, 9, 0, 0, 0, time.UTC))
	tFeb2 := mustTimestampMs(t, time.Date(2026, 2, 20, 18, 45, 0, 0, time.UTC))

	delivJan1 := mustTimestampMs(t, time.Date(2026, 1, 10, 12, 1, 0, 0, time.UTC))
	delivJan2 := mustTimestampMs(t, time.Date(2026, 1, 5, 8, 31, 0, 0, time.UTC))
	revFeb1 := mustTimestampMs(t, time.Date(2026, 2, 14, 9, 5, 0, 0, time.UTC))
	delivFeb2 := mustTimestampMs(t, time.Date(2026, 2, 20, 18, 46, 0, 0, time.UTC))

	stJan1, err := core.DeliveryStatusFromParts(core.DeliveryStateDelivered, &delivJan1, nil)
	if err != nil {
		t.Fatalf("DeliveryStatusFromParts: %v", err)
	}
	stJan2, err := core.DeliveryStatusFromParts(core.DeliveryStateDelivered, &delivJan2, nil)
	if err != nil {
		t.Fatalf("DeliveryStatusFromParts: %v", err)
	}
	stFeb1, err := core.DeliveryStatusFromParts(core.DeliveryStateRevoked, nil, &revFeb1)
	if err != nil {
		t.Fatalf("DeliveryStatusFromParts: %v", err)
	}
	stFeb2, err := core.DeliveryStatusFromParts(core.DeliveryStateDelivered, &delivFeb2, nil)
	if err != nil {
		t.Fatalf("DeliveryStatusFromParts: %v", err)
	}

	thread1 := "ops-jan"
	ackNote := "finished-note-sensitive"
	ackTimeout := uint64(60)
	msgs := []core.MessageRecord{
		{
			ID:                mustMessageID(t, 10),
			FromSession:       mustSessionID(t, "alice"),
			ToSession:         mustSessionID(t, "bob"),
			ThreadID:          &thread1,
			Body:              "jan-later-ts-lower-id",
			Status:            stJan1,
			CreatedAt:         tJan1,
			AckState:          core.AckStateFinished,
			AckNote:           &ackNote,
			RequireAck:        true,
			AckTimeoutSeconds: &ackTimeout,
			DeliveryAttempts:  1,
		},
		{
			ID:               mustMessageID(t, 11),
			FromSession:      mustSessionID(t, "bob"),
			ToSession:        mustSessionID(t, "alice"),
			Body:             "jan-earlier-ts-higher-id",
			Status:           stJan2,
			CreatedAt:        tJan2,
			AckState:         core.AckStateUnacked,
			DeliveryAttempts: 1,
		},
		{
			ID:               mustMessageID(t, 20),
			FromSession:      mustSessionID(t, "alice"),
			ToSession:        mustSessionID(t, "charlie"),
			Body:             "feb-revoked-body",
			Status:           stFeb1,
			CreatedAt:        tFeb1,
			AckState:         core.AckStateUnacked,
			DeliveryAttempts: 0,
		},
		{
			ID:               mustMessageID(t, 21),
			FromSession:      mustSessionID(t, "charlie"),
			ToSession:        mustSessionID(t, "alice"),
			Body:             "feb-delivered-body",
			Status:           stFeb2,
			CreatedAt:        tFeb2,
			AckState:         core.AckStateUnacked,
			DeliveryAttempts: 1,
		},
	}

	if _, err := w.SealMessages(msgs); err != nil {
		t.Fatalf("SealMessages: %v", err)
	}
	return dir, secretCanary
}

func TestExportCloudEventsSchemaValidationIdempotencyAndRedaction(t *testing.T) {
	dir, secretCanary := seedArchivePartitions(t)
	catalog, err := eventlog.LoadEmbeddedSchemaCatalog()
	if err != nil {
		t.Fatalf("LoadEmbeddedSchemaCatalog: %v", err)
	}

	var firstRun, secondRun bytes.Buffer
	res1, err := archive.Export(dir, &firstRun, archive.ExportOptions{
		Format:      archive.ExportFormatCloudEvents,
		IncludeBody: false,
		NodeID:      "node-east",
	})
	if err != nil {
		t.Fatalf("Export first run: %v", err)
	}
	res2, err := archive.Export(dir, &secondRun, archive.ExportOptions{
		Format:      archive.ExportFormatCloudEvents,
		IncludeBody: false,
		NodeID:      "node-east",
	})
	if err != nil {
		t.Fatalf("Export second run: %v", err)
	}

	if res1.RecordsExported != 4 || res1.PartitionsScanned != 2 {
		t.Fatalf("unexpected export result: %+v", res1)
	}
	if res1 != res2 {
		t.Fatalf("export results differ across re-runs: %+v vs %+v", res1, res2)
	}
	if !bytes.Equal(firstRun.Bytes(), secondRun.Bytes()) {
		t.Fatalf("re-export is not byte-idempotent")
	}
	if strings.Contains(firstRun.String(), secretCanary) || strings.Contains(firstRun.String(), "session_secret") {
		t.Fatalf("secret leaked into CloudEvents export")
	}

	lines := strings.Split(strings.TrimSpace(firstRun.String()), "\n")
	if len(lines) != 4 {
		t.Fatalf("expected 4 NDJSON lines, got %d", len(lines))
	}

	// Expected order: (CreatedAt ASC, MessageId ASC) -> 11 (Jan 5), 10 (Jan 10), 20 (Feb 14), 21 (Feb 20).
	expectedOrder := []int64{11, 10, 20, 21}
	for i, line := range lines {
		var env eventlog.Envelope
		if err := json.Unmarshal([]byte(line), &env); err != nil {
			t.Fatalf("line %d: unmarshal envelope: %v", i, err)
		}
		if err := catalog.ValidateEnvelope(env); err != nil {
			t.Fatalf("line %d: Draft 2020-12 schema validation failed: %v", i, err)
		}
		if env.Source != "urn:agentelegraph:node:node-east" {
			t.Fatalf("line %d: unexpected source %q", i, env.Source)
		}

		var data eventlog.MessageSentData
		if err := json.Unmarshal(env.Data, &data); err != nil {
			t.Fatalf("line %d: unmarshal data: %v", i, err)
		}
		if data.MessageID != expectedOrder[i] {
			t.Fatalf("line %d: expected message_id %d, got %d", i, expectedOrder[i], data.MessageID)
		}
		if data.Body != nil {
			t.Fatalf("line %d: expected redacted body (nil), got %q", i, *data.Body)
		}
		if data.BodyBytes <= 0 || len(data.BodySHA256) != 64 {
			t.Fatalf("line %d: expected valid body_bytes and body_sha256, got %d / %q", i, data.BodyBytes, data.BodySHA256)
		}
	}

	// Verify --include-body emits raw body and still passes Draft 2020-12 schema validation.
	var withBody bytes.Buffer
	if _, err := archive.Export(dir, &withBody, archive.ExportOptions{
		Format:      archive.ExportFormatCloudEvents,
		IncludeBody: true,
	}); err != nil {
		t.Fatalf("Export with body: %v", err)
	}
	bodyLines := strings.Split(strings.TrimSpace(withBody.String()), "\n")
	var firstEnv eventlog.Envelope
	if err := json.Unmarshal([]byte(bodyLines[0]), &firstEnv); err != nil {
		t.Fatalf("unmarshal first with-body envelope: %v", err)
	}
	if err := catalog.ValidateEnvelope(firstEnv); err != nil {
		t.Fatalf("with-body envelope failed schema validation: %v", err)
	}
	var firstData eventlog.MessageSentData
	if err := json.Unmarshal(firstEnv.Data, &firstData); err != nil {
		t.Fatalf("unmarshal first with-body data: %v", err)
	}
	if firstData.Body == nil || *firstData.Body != "jan-earlier-ts-higher-id" {
		t.Fatalf("expected raw body in --include-body mode, got %v", firstData.Body)
	}
	wantHash := sha256.Sum256([]byte(*firstData.Body))
	if firstData.BodySHA256 != hex.EncodeToString(wantHash[:]) {
		t.Fatalf("body_sha256 mismatch: got %s", firstData.BodySHA256)
	}
}

func TestExportJSONLRedactionTimeWindowAndFilePermissions(t *testing.T) {
	dir, _ := seedArchivePartitions(t)

	after := time.Date(2026, 1, 10, 0, 0, 0, 0, time.UTC)
	before := time.Date(2026, 2, 15, 0, 0, 0, 0, time.UTC)

	var redactedBuf bytes.Buffer
	res, err := archive.Export(dir, &redactedBuf, archive.ExportOptions{
		Format:      archive.ExportFormatJSONL,
		IncludeBody: false,
		After:       &after,
		Before:      &before,
	})
	if err != nil {
		t.Fatalf("Export jsonl redacted: %v", err)
	}
	if res.RecordsExported != 2 {
		t.Fatalf("expected 2 records in window [2026-01-10, 2026-02-15], got %d", res.RecordsExported)
	}

	lines := strings.Split(strings.TrimSpace(redactedBuf.String()), "\n")
	if len(lines) != 2 {
		t.Fatalf("expected 2 lines, got %d", len(lines))
	}
	var rec0 archive.ExportedJSONLRecord
	if err := json.Unmarshal([]byte(lines[0]), &rec0); err != nil {
		t.Fatalf("unmarshal jsonl record: %v", err)
	}
	if rec0.MessageID != 10 {
		t.Fatalf("expected first windowed record id 10, got %d", rec0.MessageID)
	}
	if rec0.Body != nil || rec0.AckNote != nil {
		t.Fatalf("expected redacted body and ack_note, got body=%v ack_note=%v", rec0.Body, rec0.AckNote)
	}
	if rec0.BodyBytes != len("jan-later-ts-lower-id") || len(rec0.BodySHA256) != 64 {
		t.Fatalf("expected valid body_bytes/body_sha256, got %d / %q", rec0.BodyBytes, rec0.BodySHA256)
	}

	// Test ExportToFile with IncludeBody: true and verify 0o600 permissions.
	outPath := filepath.Join(t.TempDir(), "nested", "export.jsonl")
	fileRes, err := archive.ExportToFile(dir, outPath, archive.ExportOptions{
		Format:      archive.ExportFormatJSONL,
		IncludeBody: true,
		After:       &after,
		Before:      &before,
	})
	if err != nil {
		t.Fatalf("ExportToFile: %v", err)
	}
	if fileRes.RecordsExported != 2 {
		t.Fatalf("expected 2 exported records in file, got %d", fileRes.RecordsExported)
	}
	if runtime.GOOS != "windows" {
		info, err := os.Stat(outPath)
		if err != nil {
			t.Fatalf("stat outPath: %v", err)
		}
		if mode := info.Mode().Perm(); mode != 0o600 {
			t.Fatalf("expected 0o600 permissions on export file, got %#o", mode)
		}
	}
	raw, err := os.ReadFile(outPath)
	if err != nil {
		t.Fatalf("read outPath: %v", err)
	}
	if !strings.Contains(string(raw), "jan-later-ts-lower-id") || !strings.Contains(string(raw), "finished-note-sensitive") {
		t.Fatalf("expected raw body and ack_note in --include-body JSONL export")
	}

	// Reject inverted window.
	if _, err := archive.Export(dir, &bytes.Buffer{}, archive.ExportOptions{
		Format: archive.ExportFormatJSONL,
		After:  &before,
		Before: &after,
	}); err == nil {
		t.Fatalf("expected error when After > Before")
	}
}

func TestPurgePartitionsSafetyGuards(t *testing.T) {
	dir, _ := seedArchivePartitions(t)

	// Neither All nor Before -> error.
	if _, err := archive.PurgePartitions(dir, archive.PurgeOptions{}); err == nil {
		t.Fatalf("expected error when neither All nor Before is set")
	}
	// Both All and Before -> error.
	now := time.Now().UTC()
	if _, err := archive.PurgePartitions(dir, archive.PurgeOptions{All: true, Before: &now}); err == nil {
		t.Fatalf("expected error when both All and Before are set")
	}

	// Partial-month cutoff: 2026-02-15 encloses 2026-01 completely, but overlaps 2026-02
	// (which has messages on Feb 14 and Feb 20). 2026-01 must be deleted; 2026-02 must be skipped.
	cutoff := time.Date(2026, 2, 15, 0, 0, 0, 0, time.UTC)
	res, err := archive.PurgePartitions(dir, archive.PurgeOptions{Before: &cutoff})
	if err != nil {
		t.Fatalf("PurgePartitions(before): %v", err)
	}
	if len(res.Deleted) != 1 || res.Deleted[0].Month != "2026-01" {
		t.Fatalf("expected only 2026-01 deleted, got %+v", res.Deleted)
	}
	if len(res.Skipped) != 1 || res.Skipped[0].Month != "2026-02" {
		t.Fatalf("expected 2026-02 skipped, got %+v", res.Skipped)
	}
	if res.DeletedMessages != 2 || res.ReclaimedBytes <= 0 {
		t.Fatalf("unexpected purge counts: %+v", res)
	}
	if _, err := os.Stat(archive.PartitionPath(dir, "2026-01")); !os.IsNotExist(err) {
		t.Fatalf("expected 2026-01 partition removed")
	}
	if _, err := os.Stat(archive.ManifestPath(dir, "2026-01")); !os.IsNotExist(err) {
		t.Fatalf("expected 2026-01 manifest removed")
	}
	if _, err := os.Stat(archive.PartitionPath(dir, "2026-02")); err != nil {
		t.Fatalf("expected 2026-02 partition preserved: %v", err)
	}

	// Purge remaining with All: true.
	allRes, err := archive.PurgePartitions(dir, archive.PurgeOptions{All: true})
	if err != nil {
		t.Fatalf("PurgePartitions(all): %v", err)
	}
	if len(allRes.Deleted) != 1 || allRes.Deleted[0].Month != "2026-02" || len(allRes.Skipped) != 0 {
		t.Fatalf("unexpected purge --all result: %+v", allRes)
	}

	// Missing directory degrades cleanly with zero error.
	missingRes, err := archive.PurgePartitions(filepath.Join(t.TempDir(), "does-not-exist"), archive.PurgeOptions{All: true})
	if err != nil {
		t.Fatalf("PurgePartitions on missing dir failed: %v", err)
	}
	if len(missingRes.Deleted) != 0 || len(missingRes.Skipped) != 0 {
		t.Fatalf("expected empty result on missing dir, got %+v", missingRes)
	}
}

func TestInspectStatusAndSweeperDryRun(t *testing.T) {
	tmp := t.TempDir()
	dbPath := filepath.Join(tmp, "broker.bbolt")
	archiveDir := filepath.Join(tmp, "archive")

	store, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = store.Close() }()

	oldTime := mustTimestampMs(t, time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC))
	alice := mustRegister(t, store, "alice", oldTime)
	bob := mustRegister(t, store, "bob", oldTime)

	// 1 terminal delivered message (archivable) and 1 pending live message (not archivable).
	if _, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "terminal-body",
		Now:         oldTime,
	}); err != nil {
		t.Fatalf("SendMessage terminal: %v", err)
	}
	if _, err := store.DrainUnread(bob, oldTime, core.RedeliveryPolicy{}); err != nil {
		t.Fatalf("DrainUnread: %v", err)
	}
	if _, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "live-pending-body",
		Now:         oldTime,
	}); err != nil {
		t.Fatalf("SendMessage live: %v", err)
	}

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            time.Hour,
		MaxAge:            24 * time.Hour,
		MaxActiveBytes:    100 * 1024 * 1024,
		MaxActiveMessages: 1000,
		TargetRatio:       0.8,
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}

	sweeper, err := archive.NewSweeper(archive.SweeperOptions{
		Store:      store,
		ArchiveDir: archiveDir,
		Policy:     policy,
		Now:        func() time.Time { return time.Date(2026, 2, 1, 0, 0, 0, 0, time.UTC) },
	})
	if err != nil {
		t.Fatalf("NewSweeper: %v", err)
	}

	// DryRun must select the 1 terminal message without writing archive files or deleting from bbolt.
	dryRes, err := sweeper.DryRun()
	if err != nil {
		t.Fatalf("DryRun: %v", err)
	}
	if len(dryRes.Plan.Selected) != 1 || dryRes.ArchivedCount != 0 || dryRes.DeletedCount != 0 {
		t.Fatalf("unexpected DryRun result: %+v", dryRes)
	}
	if _, err := os.Stat(archiveDir); !os.IsNotExist(err) {
		t.Fatalf("DryRun should not create archive directory")
	}
	if got := len(store.State().Messages); got != 2 {
		t.Fatalf("DryRun mutated active messages: expected 2, got %d", got)
	}

	// InspectStatus before sweep: 2 active (1 live, 1 terminal), 0 segments.
	stBefore, err := archive.InspectStatus(store, archiveDir)
	if err != nil {
		t.Fatalf("InspectStatus before sweep: %v", err)
	}
	if stBefore.BboltFileBytes <= 0 || stBefore.ActiveMessages != 2 || stBefore.ActiveLiveMessages != 1 || stBefore.ActiveTerminalMessages != 1 || stBefore.SegmentCount != 0 {
		t.Fatalf("unexpected status before sweep: %+v", stBefore)
	}

	// Real sweep archives the 1 terminal message.
	sweepRes, err := sweeper.Sweep()
	if err != nil {
		t.Fatalf("Sweep: %v", err)
	}
	if sweepRes.ArchivedCount != 1 || sweepRes.DeletedCount != 1 {
		t.Fatalf("unexpected Sweep result: %+v", sweepRes)
	}

	// InspectStatus after sweep: 1 active live, 0 active terminal, 1 segment (2026-01).
	stAfter, err := archive.InspectStatus(store, archiveDir)
	if err != nil {
		t.Fatalf("InspectStatus after sweep: %v", err)
	}
	if stAfter.ActiveMessages != 1 || stAfter.ActiveLiveMessages != 1 || stAfter.ActiveTerminalMessages != 0 {
		t.Fatalf("unexpected active counts after sweep: %+v", stAfter)
	}
	if stAfter.SegmentCount != 1 || stAfter.ArchivedMessages != 1 || stAfter.TotalCompressedBytes <= 0 || stAfter.TotalUncompressedBytes <= 0 {
		t.Fatalf("unexpected archive counts after sweep: %+v", stAfter)
	}
	if stAfter.Segments[0].Month != "2026-01" || stAfter.Segments[0].MinCreatedAt == "" || stAfter.Segments[0].MaxCreatedAt == "" {
		t.Fatalf("unexpected segment status: %+v", stAfter.Segments[0])
	}
}

func TestArchivedMessageV1FixtureAndExportedJSONLRedaction(t *testing.T) {
	// Pinned archive_schema_version: 1 NDJSON line matching the on-disk archive format.
	const pinnedV1Line = `{"archive_schema_version":1,"id":"019bc137-082b-77e8-b036-b623b267281e","time":"2026-01-15T10:20:30.123000000Z","message_id":1,"from_session":"alice","to_session":"bob","thread_id":"thread-alpha","idempotency_key":"idem-key-1","body":"sealed v1 payload","metadata":{"k1":"v1","k2":"v2"},"delivery_state":"delivered","delivered_at_ms":1768472460000,"created_at_ms":1768472430123,"ack_state":"finished","ack_updated_at_ms":1768472520000,"ack_note":"completed cleanly","require_ack":true,"ack_timeout_seconds":120,"delivery_attempts":2,"ack_expired":false,"origin_node":"node-west","origin_message_id":99,"envelope_id":"01960000-0000-7000-8000-000000000001"}`

	rec, err := archive.UnmarshalArchivedMessage([]byte(pinnedV1Line))
	if err != nil {
		t.Fatalf("UnmarshalArchivedMessage(pinnedV1Line): %v", err)
	}
	msg, err := rec.ToMessageRecord()
	if err != nil {
		t.Fatalf("ToMessageRecord: %v", err)
	}
	rebuilt, err := archive.NewArchivedMessage(msg)
	if err != nil {
		t.Fatalf("NewArchivedMessage: %v", err)
	}
	rebuiltLine, err := rebuilt.MarshalNDJSON()
	if err != nil {
		t.Fatalf("MarshalNDJSON: %v", err)
	}
	// Replace only the deterministic UUID if fixture ID differs, then verify exact v1 schema parity.
	if rebuilt.ID != rec.ID {
		wantID, idErr := archive.DeterministicArchiveUUIDv7(msg.CreatedAt, msg.ID)
		if idErr != nil {
			t.Fatalf("DeterministicArchiveUUIDv7: %v", idErr)
		}
		if rebuilt.ID != wantID {
			t.Fatalf("DeterministicArchiveUUIDv7 mismatch: got=%s want=%s", rebuilt.ID, wantID)
		}
		rebuilt.ID = rec.ID
		rebuiltLine, err = rebuilt.MarshalNDJSON()
		if err != nil {
			t.Fatalf("MarshalNDJSON normalized: %v", err)
		}
	}
	if string(rebuiltLine) != pinnedV1Line {
		t.Fatalf("archive v1 NDJSON drifted:\n got: %s\nwant: %s", rebuiltLine, pinnedV1Line)
	}

	// Verify ExportedJSONLRecord omits raw body and ack_note when redacted (and clears embedded fields).
	redacted := archive.NewExportedJSONLRecord(rec, false)
	if redacted.Body != nil || redacted.AckNote != nil || redacted.MessageRecordPayloadV1.Body != "" || redacted.MessageRecordPayloadV1.AckNote != nil {
		t.Fatalf("expected redacted ExportedJSONLRecord to clear raw body/ack_note, got %+v", redacted)
	}
	redactedRaw, err := json.Marshal(redacted)
	if err != nil {
		t.Fatalf("json.Marshal(redacted): %v", err)
	}
	if strings.Contains(string(redactedRaw), "sealed v1 payload") || strings.Contains(string(redactedRaw), "completed cleanly") {
		t.Fatalf("redacted JSONL leaked plaintext: %s", redactedRaw)
	}
	var redactedMap map[string]any
	if err := json.Unmarshal(redactedRaw, &redactedMap); err != nil {
		t.Fatalf("unmarshal redactedMap: %v", err)
	}
	if _, hasBody := redactedMap["body"]; hasBody {
		t.Fatalf("redacted JSONL must omit 'body' key: %s", redactedRaw)
	}
	if _, hasNote := redactedMap["ack_note"]; hasNote {
		t.Fatalf("redacted JSONL must omit 'ack_note' key: %s", redactedRaw)
	}

	// Verify ExportedJSONLRecord with includeBody=true emits body/ack_note and unmarshals cleanly.
	withBody := archive.NewExportedJSONLRecord(rec, true)
	withBodyRaw, err := json.Marshal(withBody)
	if err != nil {
		t.Fatalf("json.Marshal(withBody): %v", err)
	}
	var decodedExport archive.ExportedJSONLRecord
	if err := json.Unmarshal(withBodyRaw, &decodedExport); err != nil {
		t.Fatalf("json.Unmarshal(withBodyRaw): %v", err)
	}
	if decodedExport.Body == nil || *decodedExport.Body != "sealed v1 payload" {
		t.Fatalf("decoded ExportedJSONLRecord body mismatch: %v", decodedExport.Body)
	}
	if decodedExport.AckNote == nil || *decodedExport.AckNote != "completed cleanly" {
		t.Fatalf("decoded ExportedJSONLRecord ack_note mismatch: %v", decodedExport.AckNote)
	}
	if decodedExport.FromSession != "alice" || decodedExport.ToSession != "bob" || decodedExport.MessageID != 1 {
		t.Fatalf("decoded ExportedJSONLRecord metadata mismatch: %+v", decodedExport)
	}
}
