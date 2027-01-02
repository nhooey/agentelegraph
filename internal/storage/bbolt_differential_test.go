package storage_test

import (
	"errors"
	"fmt"
	"path/filepath"
	"reflect"
	"slices"
	"testing"

	bolt "go.etcd.io/bbolt"
	"pgregory.net/rapid"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

type fedEnvelopeKey struct {
	originNode core.NodeId
	envelopeID core.EnvelopeId
	remoteNode core.NodeId
}

var (
	diffSessionPool = []string{"alice", "bob", "carol", "dave", "bot"}
	diffRemotePool  = []string{"remote-a@node-b", "remote-b@node-c"}
	diffVendorPool  = []string{"codex", "claude", "agy", "opencode", "static"}
	diffThreadPool  = []string{"t-alpha", "t-beta", "t-gamma"}
	diffMcpIDPool   = []string{"mcp-1", "mcp-2", "mcp-3", "mcp-4"}
	diffNodePool    = []string{"node-a", "node-b"}
	diffIdemPool    = []string{"idem-1", "idem-2", "idem-3"}
)

type bboltDiffMachine struct {
	mem               *storage.InMemoryStore
	boltStore         *bbolt.BboltStore
	sut               storage.BrokerStore
	dir               string
	dbPath            string
	nowMs             int64
	ttlSeconds        uint64
	nextSecret        int
	nextEnvCounter    uint64
	sessionSecrets    map[core.SessionId]core.SessionSecret
	knownMsgIDs       []core.MessageId
	knownFedEnvelopes []fedEnvelopeKey
	stepCount         int
	snapshotSeq       int
	disableLifecycle  bool
}

func newBboltDiffMachine(tb testing.TB, opts *bolt.Options, wrapSUT func(*bbolt.BboltStore) storage.BrokerStore) *bboltDiffMachine {
	tb.Helper()
	dir := tb.TempDir()
	dbPath := filepath.Join(dir, "broker.bbolt")
	bs, err := bbolt.Open(dbPath, opts)
	if err != nil {
		tb.Fatalf("bbolt.Open: %v", err)
	}
	var sut storage.BrokerStore = bs
	if wrapSUT != nil {
		sut = wrapSUT(bs)
	}
	return &bboltDiffMachine{
		mem:            storage.NewInMemoryStore(),
		boltStore:      bs,
		sut:            sut,
		dir:            dir,
		dbPath:         dbPath,
		nowMs:          1_000_000,
		ttlSeconds:     60,
		sessionSecrets: map[core.SessionId]core.SessionSecret{},
	}
}

func (m *bboltDiffMachine) close() {
	if m.boltStore != nil {
		_ = m.boltStore.Close()
		m.boltStore = nil
	}
}

func (m *bboltDiffMachine) now(t *rapid.T) core.TimestampMs {
	ts, err := core.NewTimestampMs(m.nowMs)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", m.nowMs, err)
	}
	return ts
}

func (m *bboltDiffMachine) genSessionID(t *rapid.T, label string) core.SessionId {
	raw := rapid.SampledFrom(diffSessionPool).Draw(t, label)
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func (m *bboltDiffMachine) genRemoteSessionID(t *rapid.T, label string) core.SessionId {
	raw := rapid.SampledFrom(diffRemotePool).Draw(t, label)
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func (m *bboltDiffMachine) genNextSecret(t *rapid.T) core.SessionSecret {
	m.nextSecret++
	sec, err := core.ParseSessionSecret(fmt.Sprintf("sec-%04d", m.nextSecret))
	if err != nil {
		t.Fatalf("ParseSessionSecret: %v", err)
	}
	return sec
}

func (m *bboltDiffMachine) genVendor(t *rapid.T, label string) core.ClientVendor {
	raw := rapid.SampledFrom(diffVendorPool).Draw(t, label)
	v, err := core.ParseClientVendor(raw)
	if err != nil {
		t.Fatalf("ParseClientVendor(%q): %v", raw, err)
	}
	return v
}

func (m *bboltDiffMachine) genNodeID(t *rapid.T, label string) core.NodeId {
	raw := rapid.SampledFrom(diffNodePool).Draw(t, label)
	n, err := core.ParseNodeId(raw)
	if err != nil {
		t.Fatalf("ParseNodeId(%q): %v", raw, err)
	}
	return n
}

func (m *bboltDiffMachine) genOptionalThread(t *rapid.T, label string) *string {
	if !rapid.Bool().Draw(t, label+"_present") {
		return nil
	}
	s := rapid.SampledFrom(diffThreadPool).Draw(t, label)
	return &s
}

func (m *bboltDiffMachine) genOptionalMetadata(t *rapid.T, label string) map[string]string {
	if !rapid.Bool().Draw(t, label+"_present") {
		return nil
	}
	n := rapid.IntRange(1, 2).Draw(t, label+"_len")
	out := make(map[string]string, n)
	for i := range n {
		k := rapid.SampledFrom([]string{"role", "tag", "priority"}).Draw(t, fmt.Sprintf("%s_k_%d", label, i))
		v := rapid.SampledFrom([]string{"a", "b", "high"}).Draw(t, fmt.Sprintf("%s_v_%d", label, i))
		out[k] = v
	}
	return out
}

func (m *bboltDiffMachine) genRedeliveryPolicy(t *rapid.T) core.RedeliveryPolicy {
	if rapid.Bool().Draw(t, "redelivery_enabled") {
		maxAttempts := uint32(rapid.IntRange(2, 4).Draw(t, "max_attempts"))
		return core.EnabledRedeliveryPolicy(maxAttempts)
	}
	return core.DisabledRedeliveryPolicy()
}

func (m *bboltDiffMachine) genKnownOrSyntheticMsgID(t *rapid.T, label string) core.MessageId {
	if len(m.knownMsgIDs) > 0 && rapid.IntRange(0, 4).Draw(t, label+"_pick_known") > 0 {
		return rapid.SampledFrom(m.knownMsgIDs).Draw(t, label)
	}
	raw := rapid.Int64Range(1, 50).Draw(t, label+"_synthetic")
	id, err := core.NewMessageId(raw)
	if err != nil {
		t.Fatalf("NewMessageId(%d): %v", raw, err)
	}
	return id
}

func (m *bboltDiffMachine) recordMsgID(id core.MessageId) {
	if !slices.Contains(m.knownMsgIDs, id) {
		m.knownMsgIDs = append(m.knownMsgIDs, id)
	}
}

func (m *bboltDiffMachine) genActiveListeners(t *rapid.T, label string) map[core.SessionId]struct{} {
	out := make(map[core.SessionId]struct{})
	for _, raw := range diffSessionPool {
		if rapid.Bool().Draw(t, label+"_"+raw) {
			id, err := core.ParseSessionId(raw)
			if err != nil {
				t.Fatalf("ParseSessionId(%q): %v", raw, err)
			}
			out[id] = struct{}{}
		}
	}
	return out
}

// Check runs after every state machine action to verify full state parity.
func (m *bboltDiffMachine) Check(t *rapid.T) {
	if err := m.sut.HealthCheck(); err != nil {
		t.Fatalf("HealthCheck failed: %v", err)
	}
	m.verifyFullStateParity(t, "Check", m.boltStore)
}

func (m *bboltDiffMachine) verifyFullStateParity(t *rapid.T, phase string, store *bbolt.BboltStore) {
	memState := m.mem.State()
	boltState := store.State()

	if memState.NextMessageID != boltState.NextMessageID {
		t.Fatalf("%s: NextMessageID mismatch: mem=%d bolt=%d", phase, memState.NextMessageID, boltState.NextMessageID)
	}
	assertDeepEqual(t, phase+".Sessions", memState.Sessions, boltState.Sessions)
	assertDeepEqual(t, phase+".SessionSecrets", memState.SessionSecrets, boltState.SessionSecrets)
	assertDeepEqual(t, phase+".Messages", memState.Messages, boltState.Messages)

	for _, mcpID := range diffMcpIDPool {
		wantMcp, wantErr := m.mem.LoadMcpSession(mcpID)
		gotMcp, gotErr := store.LoadMcpSession(mcpID)
		assertSameError(t, phase+".LoadMcpSession("+mcpID+")", wantErr, gotErr)
		assertDeepEqual(t, phase+".LoadMcpSession("+mcpID+")", wantMcp, gotMcp)
	}
}

// --- Comparison helpers ---

func assertSameError(t *rapid.T, op string, wantErr, gotErr error) {
	t.Helper()
	if (wantErr == nil) != (gotErr == nil) {
		t.Fatalf("%s: error presence mismatch:\n  want: %v\n  got:  %v", op, wantErr, gotErr)
	}
	if wantErr == nil {
		return
	}
	var wantSE, gotSE *storage.StorageError
	if errors.As(wantErr, &wantSE) && errors.As(gotErr, &gotSE) {
		if wantSE.Kind != gotSE.Kind {
			t.Fatalf("%s: StorageError.Kind mismatch: want=%q got=%q (wantErr=%v gotErr=%v)", op, wantSE.Kind, gotSE.Kind, wantErr, gotErr)
		}
	}
	var wantDE, gotDE *core.DomainError
	if errors.As(wantErr, &wantDE) != errors.As(gotErr, &gotDE) {
		t.Fatalf("%s: DomainError presence mismatch: want=%v got=%v", op, wantErr, gotErr)
	}
	if wantDE != nil && gotDE != nil && wantDE.Code != gotDE.Code {
		t.Fatalf("%s: DomainError.Code mismatch: want=%q got=%q", op, wantDE.Code, gotDE.Code)
	}
	var wantQE, gotQE *query.QueryError
	if errors.As(wantErr, &wantQE) != errors.As(gotErr, &gotQE) {
		t.Fatalf("%s: QueryError presence mismatch: want=%v got=%v", op, wantErr, gotErr)
	}
	if wantQE != nil && gotQE != nil && wantQE.Code != gotQE.Code {
		t.Fatalf("%s: QueryError.Code mismatch: want=%q got=%q", op, wantQE.Code, gotQE.Code)
	}
}

func assertDeepEqual(t *rapid.T, op string, want, got any) {
	t.Helper()
	if !reflect.DeepEqual(want, got) {
		t.Fatalf("%s: value mismatch:\n  want: %#v\n  got:  %#v", op, want, got)
	}
}

func normalizeSlice[S ~[]E, E any](s S) S {
	if len(s) == 0 {
		return nil
	}
	return s
}

func normalizeAlertSweep(o alerts.AlertSweepOutcome) alerts.AlertSweepOutcome {
	o.Enqueued = normalizeSlice(o.Enqueued)
	o.Suppressed = normalizeSlice(o.Suppressed)
	return o
}

// --- Tests ---

// TestBboltDifferentialLockstep executes randomized operation sequences in lockstep against
// InMemoryStore and BboltStore across >= 128 rapid cases (two batches of default 100 checks = 200).
func TestBboltDifferentialLockstep(t *testing.T) {
	for _, batch := range []string{"batch_1", "batch_2"} {
		t.Run(batch, func(t *testing.T) {
			rapid.Check(t, func(rt *rapid.T) {
				m := newBboltDiffMachine(t, nil, nil)
				defer m.close()
				rt.Repeat(rapid.StateMachineActions(m))
			})
		})
	}
}
