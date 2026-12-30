package storage_test

import (
	"errors"
	"fmt"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	bolt "go.etcd.io/bbolt"
	"pgregory.net/rapid"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

// TestBboltDifferentialCompactionPreservesAllState verifies that mid-sequence bbolt.Compact
// reclaims freelist pages while preserving every active session, message, mcp_session,
// federation_index bucket entry, and monotonic next_message_id counter.
func TestBboltDifferentialCompactionPreservesAllState(t *testing.T) {
	dir := t.TempDir()
	dbPath := filepath.Join(dir, "compact-full.bbolt")
	bs, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	defer func() { _ = bs.Close() }()

	mem := storage.NewInMemoryStore()
	mustSID := func(raw string) core.SessionId {
		id, err := core.ParseSessionId(raw)
		if err != nil {
			t.Fatalf("ParseSessionId(%q): %v", raw, err)
		}
		return id
	}
	mustTS := func(ms int64) core.TimestampMs {
		ts, err := core.NewTimestampMs(ms)
		if err != nil {
			t.Fatalf("NewTimestampMs(%d): %v", ms, err)
		}
		return ts
	}
	mustVendor := func(raw string) core.ClientVendor {
		v, err := core.ParseClientVendor(raw)
		if err != nil {
			t.Fatalf("ParseClientVendor(%q): %v", raw, err)
		}
		return v
	}
	mustSecret := func(raw string) core.SessionSecret {
		s, err := core.ParseSessionSecret(raw)
		if err != nil {
			t.Fatalf("ParseSessionSecret(%q): %v", raw, err)
		}
		return s
	}

	alice := mustSID("alice")
	bob := mustSID("bob")
	stale := mustSID("stale")

	for _, reg := range []core.RegisterInput{
		{SessionID: alice, Vendor: mustVendor("claude"), Workspace: "/repo/a", Mode: core.RegisterModeListen, GeneratedSecret: mustSecret("sec-a"), SessionTTLSeconds: 60, Now: mustTS(10_000)},
		{SessionID: bob, Vendor: mustVendor("codex"), Workspace: "/repo/b", Mode: core.RegisterModeListen, GeneratedSecret: mustSecret("sec-b"), SessionTTLSeconds: 60, Now: mustTS(10_000)},
		{SessionID: stale, Vendor: mustVendor("agy"), Workspace: "/repo/s", Mode: core.RegisterModeListen, GeneratedSecret: mustSecret("sec-s"), SessionTTLSeconds: 60, Now: mustTS(1_000)},
	} {
		if _, err := mem.Register(reg); err != nil {
			t.Fatalf("mem.Register: %v", err)
		}
		if _, err := bs.Register(reg); err != nil {
			t.Fatalf("bs.Register: %v", err)
		}
	}

	// Create many large messages to stale session so PruneExpired frees pages for Compact.
	largeBody := strings.Repeat("p", 16*1024)
	for i := range 48 {
		in := core.SendMessageInput{
			FromSession: alice,
			ToSession:   stale,
			Body:        largeBody,
			Now:         mustTS(int64(10_100 + i)),
		}
		if _, err := mem.SendMessage(in); err != nil {
			t.Fatalf("mem.SendMessage: %v", err)
		}
		if _, err := bs.SendMessage(in); err != nil {
			t.Fatalf("bs.SendMessage: %v", err)
		}
	}

	// Active local message + federated outbound + mcp session.
	activeIn := core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "keep-me-active",
		Now:         mustTS(20_000),
	}
	if _, err := mem.SendMessage(activeIn); err != nil {
		t.Fatalf("mem active send: %v", err)
	}
	if _, err := bs.SendMessage(activeIn); err != nil {
		t.Fatalf("bs active send: %v", err)
	}

	origin, _ := core.ParseNodeId("node-a")
	envID, _ := core.EnvelopeIdFromTimestampAndCounter(mustTS(20_100), 1)
	fedIn := storage.RecordFederatedOutboundInput{
		OriginNode:  origin,
		EnvelopeID:  envID,
		FromSession: alice,
		ToSession:   mustSID("carol@node-b"),
		Body:        "federated-keep",
		Now:         mustTS(20_100),
	}
	wantFed, err := mem.RecordFederatedOutbound(fedIn)
	if err != nil {
		t.Fatalf("mem.RecordFederatedOutbound: %v", err)
	}
	gotFed, err := bs.RecordFederatedOutbound(fedIn)
	if err != nil {
		t.Fatalf("bs.RecordFederatedOutbound: %v", err)
	}
	if !reflect.DeepEqual(wantFed, gotFed) {
		t.Fatalf("federated outbound mismatch")
	}

	mcpRec := storage.StoredMcpSession{
		McpSessionID:         "mcp-keep",
		InitializeParamsJSON: `{"protocolVersion":"2025-03-26"}`,
		BoundSessionID:       &alice,
		SessionEpoch:         1,
		UpdatedAtMs:          mustTS(20_200),
	}
	if err := mem.SaveMcpSession(mcpRec); err != nil {
		t.Fatalf("mem.SaveMcpSession: %v", err)
	}
	if err := bs.SaveMcpSession(mcpRec); err != nil {
		t.Fatalf("bs.SaveMcpSession: %v", err)
	}

	// Prune stale session + its 48 large messages to create freelist pages.
	wantPruned, err := mem.PruneExpired(mustTS(65_000), 60)
	if err != nil {
		t.Fatalf("mem.PruneExpired: %v", err)
	}
	gotPruned, err := bs.PruneExpired(mustTS(65_000), 60)
	if err != nil || wantPruned != gotPruned || gotPruned != 1 {
		t.Fatalf("PruneExpired mismatch: want=%d got=%d err=%v", wantPruned, gotPruned, err)
	}

	sizeBefore, err := bs.FileSize()
	if err != nil {
		t.Fatalf("FileSize before compact: %v", err)
	}
	if err := bs.Compact(0); err != nil {
		t.Fatalf("Compact: %v", err)
	}
	sizeAfter, err := bs.FileSize()
	if err != nil {
		t.Fatalf("FileSize after compact: %v", err)
	}
	if sizeAfter >= sizeBefore {
		t.Fatalf("expected compacted size (%d) < pre-compact size (%d)", sizeAfter, sizeBefore)
	}

	// Close and reopen to verify on-disk integrity, including raw federation_index bucket.
	if err := bs.Close(); err != nil {
		t.Fatalf("Close: %v", err)
	}
	rawDB, err := bolt.Open(dbPath, 0o600, &bolt.Options{ReadOnly: true})
	if err != nil {
		t.Fatalf("raw bolt.Open: %v", err)
	}
	fedIndexCount := 0
	if err := rawDB.View(func(tx *bolt.Tx) error {
		fb := tx.Bucket([]byte("federation_index"))
		if fb == nil {
			return errors.New("federation_index bucket missing after compact")
		}
		return fb.ForEach(func(_, _ []byte) error {
			fedIndexCount++
			return nil
		})
	}); err != nil {
		_ = rawDB.Close()
		t.Fatalf("inspect federation_index: %v", err)
	}
	_ = rawDB.Close()
	if fedIndexCount != 1 {
		t.Fatalf("expected 1 federation_index entry after compact, got %d", fedIndexCount)
	}

	reopened, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("reopen after compact: %v", err)
	}
	defer func() { _ = reopened.Close() }()

	if !reflect.DeepEqual(mem.State(), reopened.State()) {
		t.Fatalf("state mismatch after compact+reopen:\nmem:  %#v\nbolt: %#v", mem.State(), reopened.State())
	}
	gotMcp, err := reopened.LoadMcpSession("mcp-keep")
	if err != nil || gotMcp == nil || gotMcp.BoundSessionID == nil || *gotMcp.BoundSessionID != alice {
		t.Fatalf("mcp_session lost after compact: %#v err=%v", gotMcp, err)
	}

	// Verify monotonic next_message_id continues strictly above previous max.
	prevNextID := mem.State().NextMessageID
	postIn := core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		Body:        "post-compact-monotonic",
		Now:         mustTS(70_000),
	}
	wantPost, err := mem.SendMessage(postIn)
	if err != nil {
		t.Fatalf("mem post-compact send: %v", err)
	}
	gotPost, err := reopened.SendMessage(postIn)
	if err != nil {
		t.Fatalf("bolt post-compact send: %v", err)
	}
	if !reflect.DeepEqual(wantPost, gotPost) || gotPost.Message.ID.Int64() != prevNextID {
		t.Fatalf("post-compact monotonic id mismatch: prevNext=%d want=%v got=%v", prevNextID, wantPost.Message.ID, gotPost.Message.ID)
	}
}

// --- Deterministic faulty-store shrinking canary ---

type faultyMarkExitedStore struct {
	storage.BrokerStore
}

func (f *faultyMarkExitedStore) MarkSessionExited(sessionID core.SessionId, exitedAt core.TimestampMs) (bool, error) {
	updated, err := f.BrokerStore.MarkSessionExited(sessionID, exitedAt)
	if err != nil {
		return updated, err
	}
	// Inject a deterministic divergence only when an active session is marked exited,
	// so the minimal counterexample requires Register(sid) followed by MarkSessionExited(sid) (2 ops).
	if updated {
		return false, nil
	}
	return updated, nil
}

type recordingTB struct {
	name   string
	failed bool
	logs   []string
}

func (r *recordingTB) Helper()      {}
func (r *recordingTB) Name() string { return r.name }
func (r *recordingTB) Logf(format string, args ...any) {
	r.logs = append(r.logs, fmt.Sprintf(format, args...))
}
func (r *recordingTB) Log(args ...any)                   { r.logs = append(r.logs, fmt.Sprint(args...)) }
func (r *recordingTB) Skipf(format string, args ...any)  { r.Logf(format, args...) }
func (r *recordingTB) Skip(args ...any)                  { r.Log(args...) }
func (r *recordingTB) SkipNow()                          {}
func (r *recordingTB) Errorf(format string, args ...any) { r.failed = true; r.Logf(format, args...) }
func (r *recordingTB) Error(args ...any)                 { r.failed = true; r.Log(args...) }
func (r *recordingTB) Fatalf(format string, args ...any) {
	r.failed = true
	r.Logf(format, args...)
	r.FailNow()
}
func (r *recordingTB) Fatal(args ...any) { r.failed = true; r.Log(args...); r.FailNow() }
func (r *recordingTB) FailNow()          { r.failed = true; panic(canaryStop{}) }
func (r *recordingTB) Fail()             { r.failed = true }
func (r *recordingTB) Failed() bool      { return r.failed }

type canaryStop struct{}

// TestBboltDifferentialFaultyOracleCanary wraps BboltStore with an injected MarkSessionExited
// divergence and verifies that rapid catches it and shrinks the failing sequence to <= 2 operations.
func TestBboltDifferentialFaultyOracleCanary(t *testing.T) {
	// Keep rapid's intentional failure-log artifacts inside a temporary directory
	// so the canary does not pollute internal/storage/testdata/ in the working tree.
	t.Chdir(t.TempDir())
	rec := &recordingTB{name: "faulty_oracle_canary"}
	lastStepCount := 0

	func() {
		defer func() {
			if r := recover(); r != nil {
				if _, ok := r.(canaryStop); !ok {
					panic(r)
				}
			}
		}()
		rapid.Check(rec, func(rt *rapid.T) {
			m := newBboltDiffMachine(t, &bolt.Options{NoSync: true}, func(bs *bbolt.BboltStore) storage.BrokerStore {
				return &faultyMarkExitedStore{BrokerStore: bs}
			})
			m.disableLifecycle = true
			defer func() {
				lastStepCount = m.stepCount
				m.close()
			}()
			rt.Repeat(map[string]func(*rapid.T){
				"Register":          m.Register,
				"SendMessage":       m.SendMessage,
				"MarkSessionExited": m.MarkSessionExited,
				"DrainUnread":       m.DrainUnread,
				"AdvanceClock":      m.AdvanceClock,
			})
		})
	}()

	if !rec.Failed() {
		t.Fatalf("expected rapid oracle to catch injected MarkSessionExited divergence, but it passed")
	}
	if lastStepCount == 0 || lastStepCount > 2 {
		t.Fatalf("expected rapid to shrink failing sequence to <= 2 operations, got %d operations\nlogs:\n%s",
			lastStepCount, strings.Join(rec.logs, "\n"))
	}
	t.Logf("faulty-store canary caught divergence and shrank to %d operation(s)", lastStepCount)
}
