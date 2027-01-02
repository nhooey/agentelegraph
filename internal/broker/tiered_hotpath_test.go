package broker

import (
	"context"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
)

type spyTieredMetrics struct {
	mu                  sync.Mutex
	listByStateCalls    [][]core.DeliveryState
	unfilteredListCalls int
}

type spyTieredStore struct {
	*storage.InMemoryStore

	runArchiveIO         func(func() error) error
	metrics              *spyTieredMetrics
	onArchiveQueryOpened func()
}

func (s *spyTieredStore) WithUnlockedArchiveIO(runUnlocked func(fn func() error) error) storage.BrokerStore {
	return &spyTieredStore{
		InMemoryStore:        s.InMemoryStore,
		runArchiveIO:         runUnlocked,
		metrics:              s.metrics,
		onArchiveQueryOpened: s.onArchiveQueryOpened,
	}
}

func (s *spyTieredStore) ListMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error) {
	s.metrics.mu.Lock()
	s.metrics.unfilteredListCalls++
	s.metrics.mu.Unlock()
	return s.InMemoryStore.ListMessages(q)
}

func (s *spyTieredStore) ListMessagesByState(
	q core.MessageHistoryQuery,
	states []core.DeliveryState,
	_ *bool,
) ([]core.MessageRecord, error) {
	s.metrics.mu.Lock()
	s.metrics.listByStateCalls = append(s.metrics.listByStateCalls, slices.Clone(states))
	s.metrics.mu.Unlock()
	all, err := s.InMemoryStore.ListMessages(q)
	if err != nil {
		return nil, err
	}
	if len(states) == 0 {
		return all, nil
	}
	out := make([]core.MessageRecord, 0, len(all))
	for _, m := range all {
		if slices.Contains(states, m.Status.State()) {
			out = append(out, m)
		}
	}
	return out, nil
}

func (s *spyTieredStore) Query(q query.Query, ctx query.StorageQueryContext) (query.QueryResponse, error) {
	resp, err := s.InMemoryStore.Query(q, ctx)
	if err != nil {
		return resp, err
	}
	if q.NeedsArchive(true) && s.runArchiveIO != nil {
		if ioErr := s.runArchiveIO(func() error {
			if s.onArchiveQueryOpened != nil {
				s.onArchiveQueryOpened()
			}
			return nil
		}); ioErr != nil {
			return query.QueryResponse{}, ioErr
		}
	}
	return resp, nil
}

func TestBrokerUnlockedArchiveIOAndPendingOnlyReplyTimeout(t *testing.T) {
	clk, err := NewManualClockMillis(1_700_000_000_000)
	if err != nil {
		t.Fatalf("NewManualClockMillis: %v", err)
	}
	spy := &spyTieredStore{
		InMemoryStore: storage.NewInMemoryStore(),
		metrics:       &spyTieredMetrics{},
	}
	var svc *BrokerService
	archiveProbeRan := false
	spy.onArchiveQueryOpened = func() {
		// Acquiring svc.storeMu synchronously here deadlocks if storeMu is still held during archive I/O.
		if _, hmErr := svc.HealthMetrics(); hmErr != nil {
			t.Errorf("HealthMetrics inside unlocked archive I/O: %v", hmErr)
			return
		}
		archiveProbeRan = true
	}

	opts := DefaultBrokerOptions()
	opts.Clock = clk
	svc = NewBrokerService(spy, opts)
	t.Cleanup(func() {
		_ = svc.Shutdown(context.Background())
	})

	alice := registerSession(t, svc, "alice", "claude", nil)
	_ = registerSession(t, svc, "bob", "claude", nil)

	// 1. Query touching archive executes onArchiveQueryOpened outside svc.storeMu.
	aliceID := mustSessionID(t, "alice")
	if _, err := svc.Query(context.Background(), query.MessagesQuery(query.MessageFilter{}), &aliceID); err != nil {
		t.Fatalf("svc.Query: %v", err)
	}
	if !archiveProbeRan {
		t.Fatalf("expected archive I/O callback to execute outside storeMu")
	}

	// 2. wait_reply_seconds fallback with active push subscriber routes through
	// ListMessagesByState([pending]) instead of unfiltered ListMessages.
	svc.PushChannels().Register(aliceID, channels.ClaudeMcpChannel(channels.MCPNotifierFunc(func(_ context.Context, _ channels.MCPNotification) error {
		return nil
	})))

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Millisecond)
	defer cancel()
	if _, err := svc.Send(ctx, SendMessageParams{
		FromSession:      strPtr("alice"),
		SessionSecret:    strPtr(alice.SessionSecret),
		ToSession:        strPtr("bob"),
		ThreadID:         strPtr("pending-only-thread"),
		Body:             "ping",
		WaitReplySeconds: u64Ptr(5),
	}, nil); err != nil {
		t.Fatalf("Send(wait_reply_seconds): %v", err)
	}

	spy.metrics.mu.Lock()
	defer spy.metrics.mu.Unlock()
	if spy.metrics.unfilteredListCalls != 0 {
		t.Fatalf("expected 0 unfiltered ListMessages calls, got %d", spy.metrics.unfilteredListCalls)
	}
	if len(spy.metrics.listByStateCalls) != 1 || !slices.Equal(spy.metrics.listByStateCalls[0], []core.DeliveryState{core.DeliveryStatePending}) {
		t.Fatalf("listByStateCalls = %v, want [[pending]]", spy.metrics.listByStateCalls)
	}
}
