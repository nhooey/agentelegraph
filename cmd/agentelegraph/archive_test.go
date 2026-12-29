package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/cli"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/storage/tiered"
)

func execArchiveCLI(t *testing.T, args ...string) (string, string, error) {
	t.Helper()
	root := cli.NewRootCmd(newMigrateSqliteCmd(), newArchiveCmd())
	var stdout, stderr bytes.Buffer
	root.SetOut(&stdout)
	root.SetErr(&stderr)
	root.SetArgs(args)
	err := root.Execute()
	return stdout.String(), stderr.String(), err
}

func writeArchiveTestConfig(t *testing.T, dir, bboltPath, archiveDir string) string {
	t.Helper()
	cfgPath := filepath.Join(dir, "config.yaml")
	content := fmt.Sprintf(`node:
  id: test-node
storage:
  bbolt_path: %q
  archive:
    enabled: true
    dir: %q
    include_in_queries: true
    min_age: 1h
    max_age: 24h
    max_active_bytes: 104857600
    max_active_messages: 10000
    target_ratio: 0.8
    mode: any
    sweep_interval: 1h
    compact_after_archive: false
    compact_min_reclaim_ratio: 0.25
`, bboltPath, archiveDir)
	if err := os.WriteFile(cfgPath, []byte(content), 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	return cfgPath
}

func seedBboltForArchiveCLI(t *testing.T, dbPath string) (string, string) {
	t.Helper()
	store, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = store.Close() }()

	secretCanary := "cli-secret-canary-abcdef123456"
	janTS, _ := core.NewTimestampMs(time.Date(2025, 1, 15, 10, 0, 0, 0, time.UTC).UnixMilli())
	febTS1, _ := core.NewTimestampMs(time.Date(2025, 2, 10, 10, 0, 0, 0, time.UTC).UnixMilli())
	febTS2, _ := core.NewTimestampMs(time.Date(2025, 2, 20, 10, 0, 0, 0, time.UTC).UnixMilli())
	recentTS, _ := core.NewTimestampMs(time.Now().UTC().Add(-5 * time.Minute).UnixMilli())

	vendor, _ := core.ParseClientVendor("claude")
	alice, _ := core.ParseSessionId("alice")
	bob, _ := core.ParseSessionId("bob")
	secA, _ := core.ParseSessionSecret(secretCanary)
	secB, _ := core.ParseSessionSecret("bob-secret-9999")

	if _, err := store.Register(core.RegisterInput{
		SessionID:       alice,
		Vendor:          vendor,
		Workspace:       "/workspace/cli",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: secA,
		Now:             janTS,
	}); err != nil {
		t.Fatalf("Register alice: %v", err)
	}
	if _, err := store.Register(core.RegisterInput{
		SessionID:       bob,
		Vendor:          vendor,
		Workspace:       "/workspace/cli",
		Mode:            core.RegisterModeListen,
		GeneratedSecret: secB,
		Now:             janTS,
	}); err != nil {
		t.Fatalf("Register bob: %v", err)
	}

	// Three old delivered messages (Jan 2025, Feb 10 2025, Feb 20 2025) eligible for archival.
	for _, tc := range []struct {
		ts   core.TimestampMs
		body string
	}{
		{janTS, "jan-archived-payload-" + strings.Repeat("x", 2048)},
		{febTS1, "feb-early-payload-" + strings.Repeat("y", 2048)},
		{febTS2, "feb-late-payload-" + strings.Repeat("z", 2048)},
	} {
		if _, err := store.SendMessage(core.SendMessageInput{
			FromSession: alice,
			ToSession:   bob,
			Body:        tc.body,
			Now:         tc.ts,
		}); err != nil {
			t.Fatalf("SendMessage(%s): %v", tc.body[:10], err)
		}
		if _, err := store.DrainUnread(bob, tc.ts, core.RedeliveryPolicy{}); err != nil {
			t.Fatalf("DrainUnread: %v", err)
		}
	}

	// One recent pending message that must remain active in bbolt.
	if _, err := store.SendMessage(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "recent-live-message",
		Now:         recentTS,
	}); err != nil {
		t.Fatalf("SendMessage recent: %v", err)
	}

	return secretCanary, "recent-live-message"
}

func TestArchiveCLIEndToEndLifecycle(t *testing.T) {
	tmp := t.TempDir()
	dbPath := filepath.Join(tmp, "broker.bbolt")
	archiveDir := filepath.Join(tmp, "archive")
	cfgPath := writeArchiveTestConfig(t, tmp, dbPath, archiveDir)
	secretCanary, _ := seedBboltForArchiveCLI(t, dbPath)

	// 1. archive status --json before sweep.
	out, _, err := execArchiveCLI(t, "archive", "status", "--config", cfgPath, "--json")
	if err != nil {
		t.Fatalf("archive status --json failed: %v", err)
	}
	var statusBefore archive.ArchiveStatus
	if err := json.Unmarshal([]byte(out), &statusBefore); err != nil {
		t.Fatalf("unmarshal statusBefore: %v\n%s", err, out)
	}
	if statusBefore.ActiveMessages != 4 || statusBefore.ActiveLiveMessages != 1 || statusBefore.ActiveTerminalMessages != 3 || statusBefore.SegmentCount != 0 {
		t.Fatalf("unexpected statusBefore: %+v", statusBefore)
	}

	// 2. archive run --dry-run must NOT mutate bbolt or create archive files.
	dryOut, _, err := execArchiveCLI(t, "archive", "run", "--config", cfgPath, "--dry-run", "--json")
	if err != nil {
		t.Fatalf("archive run --dry-run failed: %v", err)
	}
	var dryRep archiveRunReport
	if err := json.Unmarshal([]byte(dryOut), &dryRep); err != nil {
		t.Fatalf("unmarshal dryRep: %v\n%s", err, dryOut)
	}
	if !dryRep.DryRun || dryRep.SelectedCount != 3 || dryRep.ArchivedCount != 0 || dryRep.DeletedCount != 0 || dryRep.Compacted {
		t.Fatalf("unexpected dry-run report: %+v", dryRep)
	}
	if _, err := os.Stat(archiveDir); !os.IsNotExist(err) {
		t.Fatalf("expected archive dir not created during --dry-run")
	}

	// 3. Real archive run --compact archives the 3 old messages and compacts bbolt.
	runOut, _, err := execArchiveCLI(t, "archive", "run", "--config", cfgPath, "--compact", "--json")
	if err != nil {
		t.Fatalf("archive run --compact failed: %v", err)
	}
	var runRep archiveRunReport
	if err := json.Unmarshal([]byte(runOut), &runRep); err != nil {
		t.Fatalf("unmarshal runRep: %v\n%s", err, runOut)
	}
	if runRep.DryRun || runRep.ArchivedCount != 3 || runRep.DeletedCount != 3 || !runRep.Compacted || len(runRep.PartitionsUpdated) != 2 {
		t.Fatalf("unexpected real run report: %+v", runRep)
	}

	// 4. archive status --json after sweep shows 1 active live message and 2 archive segments.
	outAfter, _, err := execArchiveCLI(t, "archive", "status", "--config", cfgPath, "--json")
	if err != nil {
		t.Fatalf("archive status --json after sweep failed: %v", err)
	}
	var statusAfter archive.ArchiveStatus
	if err := json.Unmarshal([]byte(outAfter), &statusAfter); err != nil {
		t.Fatalf("unmarshal statusAfter: %v", err)
	}
	if statusAfter.ActiveMessages != 1 || statusAfter.ActiveLiveMessages != 1 || statusAfter.ActiveTerminalMessages != 0 {
		t.Fatalf("unexpected active counts after sweep: %+v", statusAfter)
	}
	if statusAfter.SegmentCount != 2 || statusAfter.ArchivedMessages != 3 {
		t.Fatalf("unexpected archive counts after sweep: %+v", statusAfter)
	}

	// 5. archive export --format cloudevents: schema validation, secret canary zero leakage, byte-idempotent re-export.
	if _, _, err := execArchiveCLI(t, "archive", "export", "--config", cfgPath, "--include-body", "--redact-body"); err == nil {
		t.Fatalf("expected error for conflicting --include-body and --redact-body")
	}

	ce1, _, err := execArchiveCLI(t, "archive", "export", "--config", cfgPath, "--format", "cloudevents")
	if err != nil {
		t.Fatalf("archive export cloudevents 1: %v", err)
	}
	ce2, _, err := execArchiveCLI(t, "archive", "export", "--config", cfgPath, "--format", "cloudevents")
	if err != nil {
		t.Fatalf("archive export cloudevents 2: %v", err)
	}
	if ce1 != ce2 {
		t.Fatalf("cloudevents re-export is not byte-idempotent")
	}
	if strings.Contains(ce1, secretCanary) || strings.Contains(ce1, "session_secret") {
		t.Fatalf("secret canary leaked into cloudevents export")
	}
	if strings.Contains(ce1, "jan-archived-payload-") {
		t.Fatalf("raw message body leaked when --include-body was not passed")
	}

	catalog, err := eventlog.LoadEmbeddedSchemaCatalog()
	if err != nil {
		t.Fatalf("LoadEmbeddedSchemaCatalog: %v", err)
	}
	ceLines := strings.Split(strings.TrimSpace(ce1), "\n")
	if len(ceLines) != 3 {
		t.Fatalf("expected 3 cloudevents lines, got %d", len(ceLines))
	}
	for i, line := range ceLines {
		var env eventlog.Envelope
		if err := json.Unmarshal([]byte(line), &env); err != nil {
			t.Fatalf("line %d: unmarshal envelope: %v", i, err)
		}
		if err := catalog.ValidateEnvelope(env); err != nil {
			t.Fatalf("line %d: schema validation failed: %v", i, err)
		}
		if env.Source != "urn:agentelegraph:node:test-node" {
			t.Fatalf("line %d: expected source urn:agentelegraph:node:test-node, got %q", i, env.Source)
		}
	}

	// 6. archive export --format jsonl --include-body --out <file> (0o600).
	exportFile := filepath.Join(tmp, "exported.jsonl")
	if _, _, err := execArchiveCLI(t, "archive", "export", "--config", cfgPath, "--format", "jsonl", "--include-body", "--out", exportFile); err != nil {
		t.Fatalf("archive export jsonl --out: %v", err)
	}
	if runtime.GOOS != "windows" {
		info, err := os.Stat(exportFile)
		if err != nil {
			t.Fatalf("stat export file: %v", err)
		}
		if info.Mode().Perm() != 0o600 {
			t.Fatalf("expected 0o600 on export file, got %#o", info.Mode().Perm())
		}
	}
	rawJSONL, err := os.ReadFile(exportFile)
	if err != nil {
		t.Fatalf("read export file: %v", err)
	}
	if !strings.Contains(string(rawJSONL), "jan-archived-payload-") {
		t.Fatalf("expected raw body in --include-body jsonl export")
	}
	if strings.Contains(string(rawJSONL), secretCanary) {
		t.Fatalf("secret canary leaked into jsonl export")
	}

	// 7. Open a tiered.TieredStore over active bbolt + archiveDir and confirm merged query sees all 4 messages.
	activeStore, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("reopen bbolt for tiered store: %v", err)
	}
	defer func() { _ = activeStore.Close() }()
	ts, err := tiered.New(tiered.Options{
		Active:           activeStore,
		ArchiveDir:       archiveDir,
		IncludeInQueries: true,
	})
	if err != nil {
		t.Fatalf("tiered.New: %v", err)
	}

	incTrue := true
	nowMs, _ := core.NewTimestampMs(time.Now().UTC().UnixMilli())
	alice, _ := core.ParseSessionId("alice")
	qCtx := query.NewStorageQueryContext(nowMs, 3600).WithCaller(&alice)
	qRespBefore, err := ts.Query(query.Query{
		View:           query.QueryViewMessages,
		IncludeArchive: &incTrue,
	}, qCtx)
	if err != nil {
		t.Fatalf("tiered Query before purge: %v", err)
	}
	if len(qRespBefore.Messages) != 4 {
		t.Fatalf("expected 4 merged messages before purge, got %d", len(qRespBefore.Messages))
	}

	// 8. archive purge safety guards.
	if _, _, err := execArchiveCLI(t, "archive", "purge", "--config", cfgPath, "--all"); err == nil {
		t.Fatalf("expected purge without --yes to fail")
	}
	if _, _, err := execArchiveCLI(t, "archive", "purge", "--config", cfgPath, "--yes"); err == nil {
		t.Fatalf("expected purge without --all or --before to fail")
	}
	if _, _, err := execArchiveCLI(t, "archive", "purge", "--config", cfgPath, "--all", "--before", "2025-02-15T00:00:00Z", "--yes"); err == nil {
		t.Fatalf("expected purge with both --all and --before to fail")
	}

	// Partial-month cutoff: deletes 2025-01, skips 2025-02.
	purgePartialOut, _, err := execArchiveCLI(t, "archive", "purge", "--config", cfgPath, "--before", "2025-02-15T00:00:00Z", "--yes", "--json")
	if err != nil {
		t.Fatalf("archive purge --before failed: %v", err)
	}
	var partialRes archive.PurgeResult
	if err := json.Unmarshal([]byte(purgePartialOut), &partialRes); err != nil {
		t.Fatalf("unmarshal partialRes: %v", err)
	}
	if len(partialRes.Deleted) != 1 || partialRes.Deleted[0].Month != "2025-01" || len(partialRes.Skipped) != 1 || partialRes.Skipped[0].Month != "2025-02" {
		t.Fatalf("unexpected partial purge result: %+v", partialRes)
	}

	// Purge remaining with --all --yes while tiered store is live.
	purgeAllOut, _, err := execArchiveCLI(t, "archive", "purge", "--config", cfgPath, "--all", "--yes", "--json")
	if err != nil {
		t.Fatalf("archive purge --all --yes failed: %v", err)
	}
	var allRes archive.PurgeResult
	if err := json.Unmarshal([]byte(purgeAllOut), &allRes); err != nil {
		t.Fatalf("unmarshal allRes: %v", err)
	}
	if len(allRes.Deleted) != 1 || allRes.Deleted[0].Month != "2025-02" {
		t.Fatalf("unexpected purge --all result: %+v", allRes)
	}

	// 9. Post-purge active query continuity: zero errors, returns the 1 active message cleanly.
	qRespAfter, err := ts.Query(query.Query{
		View:           query.QueryViewMessages,
		IncludeArchive: &incTrue,
	}, qCtx)
	if err != nil {
		t.Fatalf("tiered Query after purge failed: %v", err)
	}
	if len(qRespAfter.Messages) != 1 {
		t.Fatalf("expected 1 active message after purge, got %d", len(qRespAfter.Messages))
	}
}
