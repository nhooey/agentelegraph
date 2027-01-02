package tiered_test

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/core/retention"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/storage/storagetest"
	"github.com/nhooey/agentelegraph/internal/storage/tiered"
)

func mustSID(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func mustVendor(t *testing.T, raw string) core.ClientVendor {
	t.Helper()
	v, err := core.ParseClientVendor(raw)
	if err != nil {
		t.Fatalf("ParseClientVendor(%q): %v", raw, err)
	}
	return v
}

func mustSec(t *testing.T, raw string) core.SessionSecret {
	t.Helper()
	s, err := core.ParseSessionSecret(raw)
	if err != nil {
		t.Fatalf("ParseSessionSecret(%q): %v", raw, err)
	}
	return s
}

func mustTS(t *testing.T, tm time.Time) core.TimestampMs {
	t.Helper()
	ts, err := core.NewTimestampMs(tm.UTC().UnixMilli())
	if err != nil {
		t.Fatalf("NewTimestampMs(%v): %v", tm, err)
	}
	return ts
}

func mustMID(t *testing.T, id int64) core.MessageId {
	t.Helper()
	mid, err := core.NewMessageId(id)
	if err != nil {
		t.Fatalf("NewMessageId(%d): %v", id, err)
	}
	return mid
}

func strPtr(s string) *string { return &s }
func boolPtr(b bool) *bool    { return &b }
func intPtr(i int) *int       { return &i }
func u64Ptr(u uint64) *uint64 { return &u }
func sortPtr(s query.QuerySort) *query.QuerySort {
	return &s
}

type openTracker struct {
	mu     sync.Mutex
	months []string
}

func (o *openTracker) record(month string) {
	o.mu.Lock()
	defer o.mu.Unlock()
	o.months = append(o.months, month)
}

func (o *openTracker) reset() {
	o.mu.Lock()
	defer o.mu.Unlock()
	o.months = nil
}

func (o *openTracker) opened() []string {
	o.mu.Lock()
	defer o.mu.Unlock()
	return slices.Clone(o.months)
}

type fixture struct {
	ref        *storage.InMemoryStore
	active     *bbolt.BboltStore
	tiered     *tiered.TieredStore
	tracker    *openTracker
	archiveDir string
	alice      core.SessionId
	bob        core.SessionId
	carol      core.SessionId
	now        core.TimestampMs

	// Message IDs across 2025-01 (archived), 2025-02 (archived), 2025-03 (active).
	janDeliveredID core.MessageId
	janRevokedID   core.MessageId
	febDeliveredID core.MessageId
	febAckedID     core.MessageId
	marDeliveredID core.MessageId
	marPendingID   core.MessageId

	janTime time.Time
	febTime time.Time
	marTime time.Time
}

// buildFixture replays an identical multi-month workload into an unarchived reference
// InMemoryStore and a BboltStore + archive.Sweeper, then wraps the BboltStore in a TieredStore.
func buildFixture(t *testing.T) *fixture {
	t.Helper()
	dir := t.TempDir()
	dbPath := filepath.Join(dir, "active.bbolt")
	archiveDir := filepath.Join(dir, "archive")

	active, err := bbolt.Open(dbPath, nil)
	if err != nil {
		t.Fatalf("bbolt.Open: %v", err)
	}
	t.Cleanup(func() { _ = active.Close() })

	ref := storage.NewInMemoryStore()

	alice := mustSID(t, "alice")
	bob := mustSID(t, "bob")
	carol := mustSID(t, "carol")

	janTime := time.Date(2025, 1, 15, 10, 0, 0, 0, time.UTC)
	febTime := time.Date(2025, 2, 15, 10, 0, 0, 0, time.UTC)
	marTime := time.Date(2025, 3, 15, 10, 0, 0, 0, time.UTC)
	nowTime := time.Date(2025, 3, 20, 12, 0, 0, 0, time.UTC)

	both := []storage.BrokerStore{ref, active}
	registerBoth := func(id core.SessionId, vendor, ws string, at time.Time) {
		for _, s := range both {
			if _, err := s.Register(core.RegisterInput{
				SessionID:         id,
				Vendor:            mustVendor(t, vendor),
				Workspace:         ws,
				Mode:              core.RegisterModeListen,
				GeneratedSecret:   mustSec(t, "sec-"+id.String()),
				SessionTTLSeconds: 300,
				Now:               mustTS(t, at),
			}); err != nil {
				t.Fatalf("Register(%s): %v", id, err)
			}
		}
	}

	registerBoth(alice, "antigravity", "/repo/app", janTime)
	registerBoth(bob, "claude-code", "/repo/app", janTime)
	registerBoth(carol, "codex", "/repo/other", janTime)

	sendBoth := func(in core.SendMessageInput) core.MessageId {
		var id core.MessageId
		for i, s := range both {
			stored, err := s.SendMessage(in)
			if err != nil {
				t.Fatalf("SendMessage(store %d): %v", i, err)
			}
			if i == 0 {
				id = stored.Message.ID
			} else if stored.Message.ID != id {
				t.Fatalf("message ID mismatch: ref=%s active=%s", id, stored.Message.ID)
			}
		}
		return id
	}

	drainBoth := func(to core.SessionId, at time.Time) {
		for i, s := range both {
			if _, err := s.DrainUnread(to, mustTS(t, at), core.DisabledRedeliveryPolicy()); err != nil {
				t.Fatalf("DrainUnread(store %d): %v", i, err)
			}
		}
	}

	revokeBoth := func(from core.SessionId, id core.MessageId, at time.Time) {
		for i, s := range both {
			if _, err := s.RevokeMessage(from, id, mustTS(t, at)); err != nil {
				t.Fatalf("RevokeMessage(store %d): %v", i, err)
			}
		}
	}

	ackBoth := func(in core.AckMessageInput) {
		for i, s := range both {
			if _, err := s.AckMessage(in); err != nil {
				t.Fatalf("AckMessage(store %d): %v", i, err)
			}
		}
	}

	// January 2025: 1 delivered + 1 revoked (both terminal -> will be archived into 2025-01).
	janDeliveredID := sendBoth(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		ThreadID:    strPtr("long-thread"),
		Body:        "jan delivered message",
		Now:         mustTS(t, janTime),
	})
	drainBoth(bob, janTime.Add(5*time.Minute))

	janRevokedID := sendBoth(core.SendMessageInput{
		FromSession: bob,
		ToSession:   alice,
		ThreadID:    strPtr("jan-only"),
		Body:        "jan revoked message",
		Now:         mustTS(t, janTime.Add(10*time.Minute)),
	})
	revokeBoth(bob, janRevokedID, janTime.Add(12*time.Minute))

	// February 2025: 1 delivered (unthreaded carol<->alice) + 1 delivered+finished require_ack (both archived into 2025-02).
	febDeliveredID := sendBoth(core.SendMessageInput{
		FromSession: carol,
		ToSession:   alice,
		Body:        "feb unthreaded message",
		Now:         mustTS(t, febTime),
	})
	drainBoth(alice, febTime.Add(2*time.Minute))

	febAckedID := sendBoth(core.SendMessageInput{
		FromSession:       alice,
		ToSession:         bob,
		ThreadID:          strPtr("long-thread"),
		Body:              "feb require_ack finished message",
		RequireAck:        true,
		AckTimeoutSeconds: u64Ptr(600),
		Now:               mustTS(t, febTime.Add(10*time.Minute)),
	})
	drainBoth(bob, febTime.Add(11*time.Minute))
	ackBoth(core.AckMessageInput{
		CallerSession: bob,
		MessageID:     febAckedID,
		Status:        core.AckStatusFinished,
		Note:          strPtr("done"),
		Now:           mustTS(t, febTime.Add(15*time.Minute)),
	})

	// March 2025: 1 recent delivered + 1 pending (both remain in active bbolt).
	marDeliveredID := sendBoth(core.SendMessageInput{
		FromSession: bob,
		ToSession:   alice,
		ThreadID:    strPtr("long-thread"),
		Body:        "mar recent delivered message",
		Now:         mustTS(t, marTime),
	})
	drainBoth(alice, marTime.Add(2*time.Minute))

	marPendingID := sendBoth(core.SendMessageInput{
		FromSession: alice,
		ToSession:   bob,
		ThreadID:    strPtr("long-thread"),
		Body:        "mar pending message",
		Now:         mustTS(t, marTime.Add(5*time.Minute)),
	})

	// Sweep terminal messages older than 14 days as of 2025-03-20 -> archives 2025-01 and 2025-02, keeps 2025-03 active.
	sweeper, err := archive.NewSweeper(archive.SweeperOptions{
		Store:      active,
		ArchiveDir: archiveDir,
		Policy: retention.Policy{
			MaxAge: 14 * 24 * time.Hour,
		},
		Now: func() time.Time { return nowTime },
	})
	if err != nil {
		t.Fatalf("NewSweeper: %v", err)
	}
	res, err := sweeper.Sweep()
	if err != nil {
		t.Fatalf("Sweep: %v", err)
	}
	if res.ArchivedCount != 4 || res.DeletedCount != 4 {
		t.Fatalf("expected 4 archived & deleted messages, got archived=%d deleted=%d", res.ArchivedCount, res.DeletedCount)
	}

	// Verify active bbolt only holds the 2 March messages now.
	if got := len(active.State().Messages); got != 2 {
		t.Fatalf("expected 2 active messages remaining in bbolt, got %d", got)
	}

	tracker := &openTracker{}
	reader := tiered.NewArchiveReader(archiveDir, tiered.WithOnPartitionOpen(tracker.record))
	ts, err := tiered.New(tiered.Options{
		Active:           active,
		Archive:          reader,
		IncludeInQueries: true,
	})
	if err != nil {
		t.Fatalf("tiered.New: %v", err)
	}

	return &fixture{
		ref:            ref,
		active:         active,
		tiered:         ts,
		tracker:        tracker,
		archiveDir:     archiveDir,
		alice:          alice,
		bob:            bob,
		carol:          carol,
		now:            mustTS(t, nowTime),
		janDeliveredID: janDeliveredID,
		janRevokedID:   janRevokedID,
		febDeliveredID: febDeliveredID,
		febAckedID:     febAckedID,
		marDeliveredID: marDeliveredID,
		marPendingID:   marPendingID,
		janTime:        janTime,
		febTime:        febTime,
		marTime:        marTime,
	}
}

func assertQueryEqual(t *testing.T, name string, got, want query.QueryResponse) {
	t.Helper()
	gotJSON, err := json.Marshal(got)
	if err != nil {
		t.Fatalf("%s: marshal got: %v", name, err)
	}
	wantJSON, err := json.Marshal(want)
	if err != nil {
		t.Fatalf("%s: marshal want: %v", name, err)
	}
	if string(gotJSON) != string(wantJSON) {
		t.Fatalf("%s: query response mismatch\n got: %s\nwant: %s", name, string(gotJSON), string(wantJSON))
	}
}

func TestTieredQueryParityWithUnarchivedReference(t *testing.T) {
	fx := buildFixture(t)
	ctx := query.NewStorageQueryContext(fx.now, 300).WithCaller(&fx.alice)

	febAfter := mustTS(t, fx.febTime.Add(-time.Hour))
	febBefore := mustTS(t, fx.febTime.Add(time.Hour))

	cases := []struct {
		name string
		q    query.Query
	}{
		{
			name: "messages all default sort",
			q:    query.MessagesQuery(query.MessageFilter{}),
		},
		{
			name: "messages id_asc with since_id",
			q: query.Query{
				View: query.QueryViewMessages,
				Messages: &query.MessageFilter{
					SinceID: &fx.janDeliveredID,
				},
				Sort:  sortPtr(query.QuerySortIDAsc),
				Limit: intPtr(4),
			},
		},
		{
			name: "messages metadata only include_body false",
			q: query.Query{
				View:        query.QueryViewMessages,
				IncludeBody: boolPtr(false),
				Sort:        sortPtr(query.QuerySortCreatedAsc),
			},
		},
		{
			name: "messages filtered by thread spanning archived and active",
			q: query.MessagesQuery(query.MessageFilter{
				ThreadID: strPtr("long-thread"),
			}),
		},
		{
			name: "messages filtered by state delivered",
			q: query.MessagesQuery(query.MessageFilter{
				State: []core.DeliveryState{core.DeliveryStateDelivered},
			}),
		},
		{
			name: "messages filtered by state revoked",
			q: query.MessagesQuery(query.MessageFilter{
				State: []core.DeliveryState{core.DeliveryStateRevoked},
			}),
		},
		{
			name: "messages filtered by state pending",
			q: query.MessagesQuery(query.MessageFilter{
				State: []core.DeliveryState{core.DeliveryStatePending},
			}),
		},
		{
			name: "messages time-bounded to february",
			q: query.MessagesQuery(query.MessageFilter{
				CreatedAfterMs:  &febAfter,
				CreatedBeforeMs: &febBefore,
			}),
		},
		{
			name: "messages filtered by ack_state finished",
			q: query.MessagesQuery(query.MessageFilter{
				AckState: []core.AckState{core.AckStateFinished},
			}),
		},
		{
			name: "threads all spanning archived and active",
			q:    query.ThreadsQuery(query.MessageFilter{}),
		},
		{
			name: "threads filtered by peer bob",
			q: query.ThreadsQuery(query.MessageFilter{
				Peer: strPtr("bob"),
			}),
		},
		{
			name: "summary counts_by_state",
			q:    query.SummaryQuery(query.SummaryGroupCountsByState),
		},
		{
			name: "summary unread_by_sender",
			q:    query.SummaryQuery(query.SummaryGroupUnreadBySender),
		},
		{
			name: "summary unread_by_recipient",
			q:    query.SummaryQuery(query.SummaryGroupUnreadByRecipient),
		},
		{
			name: "summary counts_by_vendor",
			q:    query.SummaryQuery(query.SummaryGroupCountsByVendor),
		},
		{
			name: "sessions view",
			q:    query.SessionsQuery(query.SessionSelector{}),
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			want, err := fx.ref.Query(tc.q, ctx)
			if err != nil {
				t.Fatalf("ref.Query: %v", err)
			}
			got, err := fx.tiered.Query(tc.q, ctx)
			if err != nil {
				t.Fatalf("tiered.Query: %v", err)
			}
			assertQueryEqual(t, tc.name, got, want)
		})
	}
}

func TestTieredPartitionPruningNeverOpensUnrelatedMonths(t *testing.T) {
	fx := buildFixture(t)
	ctx := query.NewStorageQueryContext(fx.now, 300).WithCaller(&fx.alice)

	// 1. Time-bounded query targeting only 2025-02 must open ONLY 2025-02.
	fx.tracker.reset()
	febAfter := mustTS(t, fx.febTime.Add(-time.Hour))
	febBefore := mustTS(t, fx.febTime.Add(time.Hour))
	resp, err := fx.tiered.Query(query.MessagesQuery(query.MessageFilter{
		CreatedAfterMs:  &febAfter,
		CreatedBeforeMs: &febBefore,
	}), ctx)
	if err != nil {
		t.Fatalf("feb query: %v", err)
	}
	if len(resp.Messages) != 2 {
		t.Fatalf("expected 2 feb messages, got %d", len(resp.Messages))
	}
	if got := fx.tracker.opened(); !reflect.DeepEqual(got, []string{"2025-02"}) {
		t.Fatalf("feb time-bounded query opened %v, want [2025-02]", got)
	}

	// 2. Time-bounded query targeting only 2025-03 (active only) must open ZERO archive partitions.
	fx.tracker.reset()
	marAfter := mustTS(t, fx.marTime.Add(-time.Hour))
	resp, err = fx.tiered.Query(query.MessagesQuery(query.MessageFilter{
		CreatedAfterMs: &marAfter,
	}), ctx)
	if err != nil {
		t.Fatalf("mar query: %v", err)
	}
	if len(resp.Messages) != 2 {
		t.Fatalf("expected 2 mar messages, got %d", len(resp.Messages))
	}
	if got := fx.tracker.opened(); len(got) != 0 {
		t.Fatalf("mar time-bounded query opened %v, want none", got)
	}

	// 3. since_id above 2025-01 max ID must open ONLY 2025-02 (never 2025-01).
	fx.tracker.reset()
	resp, err = fx.tiered.Query(query.MessagesQuery(query.MessageFilter{
		SinceID: &fx.janRevokedID,
	}), ctx)
	if err != nil {
		t.Fatalf("since_id query: %v", err)
	}
	if len(resp.Messages) != 4 {
		t.Fatalf("expected 4 messages after janRevokedID, got %d", len(resp.Messages))
	}
	if got := fx.tracker.opened(); !reflect.DeepEqual(got, []string{"2025-02"}) {
		t.Fatalf("since_id query opened %v, want [2025-02]", got)
	}

	// 4. GetMessage for a 2025-01 archived message must open ONLY 2025-01.
	fx.tracker.reset()
	msg, err := fx.tiered.GetMessage(fx.alice, fx.janDeliveredID)
	if err != nil {
		t.Fatalf("GetMessage(janDeliveredID): %v", err)
	}
	if msg.Body != "jan delivered message" {
		t.Fatalf("unexpected body %q", msg.Body)
	}
	if got := fx.tracker.opened(); !reflect.DeepEqual(got, []string{"2025-01"}) {
		t.Fatalf("GetMessage(janDeliveredID) opened %v, want [2025-01]", got)
	}

	// 5. GetMessage for an active message must open ZERO archive partitions.
	fx.tracker.reset()
	msg, err = fx.tiered.GetMessage(fx.alice, fx.marPendingID)
	if err != nil {
		t.Fatalf("GetMessage(marPendingID): %v", err)
	}
	if msg.Body != "mar pending message" {
		t.Fatalf("unexpected body %q", msg.Body)
	}
	if got := fx.tracker.opened(); len(got) != 0 {
		t.Fatalf("GetMessage(active) opened %v, want none", got)
	}

	// 6. Live-state-only queries (pending, queued_for_peer) must open ZERO archive partitions.
	for _, states := range [][]core.DeliveryState{
		{core.DeliveryStatePending},
		{core.DeliveryStateQueuedForPeer},
		{core.DeliveryStatePending, core.DeliveryStateQueuedForPeer},
	} {
		fx.tracker.reset()
		if _, err := fx.tiered.Query(query.MessagesQuery(query.MessageFilter{State: states}), ctx); err != nil {
			t.Fatalf("live-state query %v: %v", states, err)
		}
		if got := fx.tracker.opened(); len(got) != 0 {
			t.Fatalf("live-state query %v opened %v, want none", states, got)
		}
	}

	// 7. include_archive: false override must open ZERO archive partitions and return only active messages.
	fx.tracker.reset()
	resp, err = fx.tiered.Query(query.Query{
		View:           query.QueryViewMessages,
		IncludeArchive: boolPtr(false),
	}, ctx)
	if err != nil {
		t.Fatalf("include_archive=false query: %v", err)
	}
	if len(resp.Messages) != 2 {
		t.Fatalf("include_archive=false expected 2 active messages, got %d", len(resp.Messages))
	}
	if got := fx.tracker.opened(); len(got) != 0 {
		t.Fatalf("include_archive=false opened %v, want none", got)
	}

	// 8. Sessions and unread/vendor summaries must open ZERO archive partitions.
	for _, q := range []query.Query{
		query.SessionsQuery(query.SessionSelector{}),
		query.SummaryQuery(query.SummaryGroupCountsByVendor),
		query.SummaryQuery(query.SummaryGroupUnreadBySender),
		query.SummaryQuery(query.SummaryGroupUnreadByRecipient),
	} {
		fx.tracker.reset()
		if _, err := fx.tiered.Query(q, ctx); err != nil {
			t.Fatalf("non-archive query %v: %v", q.View, err)
		}
		if got := fx.tracker.opened(); len(got) != 0 {
			t.Fatalf("non-archive query %v opened %v, want none", q.View, got)
		}
	}
}

func TestTieredListMessagesGetMessageAndMidSweepDeduplication(t *testing.T) {
	fx := buildFixture(t)

	// ListMessages merges active + archived identically to reference InMemoryStore
	// (this also powers Register include_recent_messages).
	for _, hq := range []core.MessageHistoryQuery{
		{CallerSession: fx.alice, Limit: 10},
		{CallerSession: fx.alice, Limit: 3},
		{CallerSession: fx.alice, ThreadID: strPtr("long-thread"), Limit: 10},
		{CallerSession: fx.alice, Peer: &fx.bob, SinceID: &fx.janDeliveredID, Limit: 2},
		{CallerSession: fx.carol, Limit: 10},
	} {
		want, err := fx.ref.ListMessages(hq)
		if err != nil {
			t.Fatalf("ref.ListMessages: %v", err)
		}
		got, err := fx.tiered.ListMessages(hq)
		if err != nil {
			t.Fatalf("tiered.ListMessages: %v", err)
		}
		if !reflect.DeepEqual(got, want) {
			t.Fatalf("ListMessages(%+v) mismatch:\n got=%+v\nwant=%+v", hq, got, want)
		}
	}

	// ListMessagesWithArchive(false) skips archive completely.
	fx.tracker.reset()
	activeOnly, err := fx.tiered.ListMessagesWithArchive(core.MessageHistoryQuery{
		CallerSession: fx.alice,
		Limit:         10,
	}, boolPtr(false))
	if err != nil {
		t.Fatalf("ListMessagesWithArchive(false): %v", err)
	}
	if len(activeOnly) != 2 {
		t.Fatalf("expected 2 active messages, got %d", len(activeOnly))
	}
	if got := fx.tracker.opened(); len(got) != 0 {
		t.Fatalf("ListMessagesWithArchive(false) opened %v, want none", got)
	}

	// GetMessage enforces authorization on archived messages.
	if _, err := fx.tiered.GetMessage(fx.carol, fx.janDeliveredID); !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("expected ErrCodeUnauthorizedSession for carol reading alice->bob archived msg, got %v", err)
	}
	if _, err := fx.tiered.GetMessageWithArchive(fx.alice, fx.janDeliveredID, boolPtr(false)); !core.HasErrorCode(err, core.ErrCodeUnknownMessage) {
		t.Fatalf("expected ErrCodeUnknownMessage when include_archive=false, got %v", err)
	}

	// Simulate mid-sweep overlap: seal marDeliveredID into archive while it still lives in active bbolt.
	marRec := fx.active.State().Messages[fx.marDeliveredID]
	writer := archive.NewWriter(fx.archiveDir)
	if _, err := writer.SealMessages([]core.MessageRecord{marRec}); err != nil {
		t.Fatalf("SealMessages overlap: %v", err)
	}

	// Merged Query and ListMessages must deduplicate by MessageId (no duplicate marDeliveredID).
	ctx := query.NewStorageQueryContext(fx.now, 300).WithCaller(&fx.alice)
	wantQ, err := fx.ref.Query(query.MessagesQuery(query.MessageFilter{}), ctx)
	if err != nil {
		t.Fatalf("ref.Query: %v", err)
	}
	gotQ, err := fx.tiered.Query(query.MessagesQuery(query.MessageFilter{}), ctx)
	if err != nil {
		t.Fatalf("tiered.Query mid-sweep: %v", err)
	}
	assertQueryEqual(t, "mid-sweep deduplication", gotQ, wantQ)

	gotList, err := fx.tiered.ListMessages(core.MessageHistoryQuery{CallerSession: fx.alice, Limit: 20})
	if err != nil {
		t.Fatalf("tiered.ListMessages mid-sweep: %v", err)
	}
	if len(gotList) != 6 {
		t.Fatalf("expected 6 deduplicated messages, got %d", len(gotList))
	}
}

func TestTieredImmutabilitySemantics(t *testing.T) {
	fx := buildFixture(t)

	// 1. DrainUnread and DrainMatchingReply consult ONLY active bbolt (zero archive opens).
	fx.tracker.reset()
	drained, err := fx.tiered.DrainUnread(fx.carol, fx.now, core.DisabledRedeliveryPolicy())
	if err != nil {
		t.Fatalf("DrainUnread: %v", err)
	}
	if len(drained) != 0 {
		t.Fatalf("expected 0 unread messages for carol, got %d", len(drained))
	}
	if got := fx.tracker.opened(); len(got) != 0 {
		t.Fatalf("DrainUnread opened archive partitions %v, want none", got)
	}

	fx.tracker.reset()
	reply, err := fx.tiered.DrainMatchingReply(fx.alice, fx.bob, strPtr("jan-only"), mustTS(t, fx.janTime.Add(-time.Hour)), fx.now, core.DisabledRedeliveryPolicy())
	if err != nil {
		t.Fatalf("DrainMatchingReply: %v", err)
	}
	if reply != nil {
		t.Fatalf("expected nil reply from archived thread, got %+v", reply)
	}
	if got := fx.tracker.opened(); len(got) != 0 {
		t.Fatalf("DrainMatchingReply opened archive partitions %v, want none", got)
	}

	// 2. RevokeMessage targeting an archived MessageId returns ErrCodeMessageNotRevocable (never ErrCodeUnknownMessage).
	_, err = fx.tiered.RevokeMessage(fx.alice, fx.janDeliveredID, fx.now)
	if !core.HasErrorCode(err, core.ErrCodeMessageNotRevocable) {
		t.Fatalf("RevokeMessage(archived) = %v, want ErrCodeMessageNotRevocable", err)
	}

	// Unauthorized caller attempting to revoke an archived message gets ErrCodeUnauthorizedSession.
	_, err = fx.tiered.RevokeMessage(fx.carol, fx.janDeliveredID, fx.now)
	if !core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) {
		t.Fatalf("RevokeMessage(archived, unauthorized) = %v, want ErrCodeUnauthorizedSession", err)
	}

	// Nonexistent message still returns ErrCodeUnknownMessage.
	_, err = fx.tiered.RevokeMessage(fx.alice, mustMID(t, 999_999), fx.now)
	if !core.HasErrorCode(err, core.ErrCodeUnknownMessage) {
		t.Fatalf("RevokeMessage(nonexistent) = %v, want ErrCodeUnknownMessage", err)
	}

	// 3. AckMessage targeting an archived MessageId returns ErrCodeArchivedReadOnly (never ErrCodeUnknownMessage).
	_, err = fx.tiered.AckMessage(core.AckMessageInput{
		CallerSession: fx.bob,
		MessageID:     fx.febAckedID,
		Status:        core.AckStatusFinished,
		Now:           fx.now,
	})
	if !core.HasErrorCode(err, core.ErrCodeArchivedReadOnly) {
		t.Fatalf("AckMessage(archived) = %v, want ErrCodeArchivedReadOnly", err)
	}

	// Unauthorized caller attempting to ack an archived message gets ErrCodeUnauthorizedAck.
	_, err = fx.tiered.AckMessage(core.AckMessageInput{
		CallerSession: fx.carol,
		MessageID:     fx.febAckedID,
		Status:        core.AckStatusFinished,
		Now:           fx.now,
	})
	if !core.HasErrorCode(err, core.ErrCodeUnauthorizedAck) {
		t.Fatalf("AckMessage(archived, unauthorized) = %v, want ErrCodeUnauthorizedAck", err)
	}

	// Nonexistent message still returns ErrCodeUnknownMessage.
	_, err = fx.tiered.AckMessage(core.AckMessageInput{
		CallerSession: fx.bob,
		MessageID:     mustMID(t, 999_999),
		Status:        core.AckStatusAccepted,
		Now:           fx.now,
	})
	if !core.HasErrorCode(err, core.ErrCodeUnknownMessage) {
		t.Fatalf("AckMessage(nonexistent) = %v, want ErrCodeUnknownMessage", err)
	}
}

func TestTieredLiveDeletionAndMissingArchiveResilience(t *testing.T) {
	fx := buildFixture(t)
	ctx := query.NewStorageQueryContext(fx.now, 300).WithCaller(&fx.alice)

	// 1. Delete 2025-01.meta.json live -> ReadManifest transparently rebuilds it with zero errors.
	if err := os.Remove(archive.ManifestPath(fx.archiveDir, "2025-01")); err != nil {
		t.Fatalf("remove 2025-01 manifest: %v", err)
	}
	resp, err := fx.tiered.Query(query.MessagesQuery(query.MessageFilter{}), ctx)
	if err != nil {
		t.Fatalf("Query after manifest deletion: %v", err)
	}
	if len(resp.Messages) != 6 {
		t.Fatalf("expected 6 messages after manifest rebuild, got %d", len(resp.Messages))
	}

	// 2. Delete 2025-01.ndjson.zst and 2025-01.meta.json live -> zero errors, returns 2025-02 + active (4 messages).
	if err := os.Remove(archive.PartitionPath(fx.archiveDir, "2025-01")); err != nil {
		t.Fatalf("remove 2025-01 partition: %v", err)
	}
	_ = os.Remove(archive.ManifestPath(fx.archiveDir, "2025-01"))

	resp, err = fx.tiered.Query(query.MessagesQuery(query.MessageFilter{}), ctx)
	if err != nil {
		t.Fatalf("Query after 2025-01 partition deletion: %v", err)
	}
	if len(resp.Messages) != 4 {
		t.Fatalf("expected 4 messages (2025-02 + active), got %d", len(resp.Messages))
	}

	// 3. Delete entire archive directory live -> zero errors, degrades cleanly to exact active bbolt set (2 messages).
	if err := os.RemoveAll(fx.archiveDir); err != nil {
		t.Fatalf("RemoveAll archiveDir: %v", err)
	}

	wantActive, err := fx.active.Query(query.MessagesQuery(query.MessageFilter{}), ctx)
	if err != nil {
		t.Fatalf("active.Query: %v", err)
	}
	gotDegraded, err := fx.tiered.Query(query.MessagesQuery(query.MessageFilter{}), ctx)
	if err != nil {
		t.Fatalf("tiered.Query after full archive removal: %v", err)
	}
	assertQueryEqual(t, "degraded active-only query", gotDegraded, wantActive)

	gotList, err := fx.tiered.ListMessages(core.MessageHistoryQuery{CallerSession: fx.alice, Limit: 20})
	if err != nil {
		t.Fatalf("tiered.ListMessages after full archive removal: %v", err)
	}
	if len(gotList) != 2 {
		t.Fatalf("expected 2 active messages after full archive removal, got %d", len(gotList))
	}

	// Missing archive dir at construction time also produces zero errors.
	missingDirStore, err := tiered.New(tiered.Options{
		Active:           fx.active,
		ArchiveDir:       filepath.Join(t.TempDir(), "does-not-exist"),
		IncludeInQueries: true,
	})
	if err != nil {
		t.Fatalf("tiered.New(missing dir): %v", err)
	}
	gotMissing, err := missingDirStore.Query(query.MessagesQuery(query.MessageFilter{}), ctx)
	if err != nil {
		t.Fatalf("missingDirStore.Query: %v", err)
	}
	assertQueryEqual(t, "missing archive dir query", gotMissing, wantActive)
}

func TestTieredListMessagesPendingOnlyAndActiveSufficientFastPath(t *testing.T) {
	fx := buildFixture(t)

	// 1. Pending-only ListMessagesByState bypasses archive decompression even when
	// IncludeInQueries=true and even with an explicit include_archive=true override.
	for _, override := range []*bool{nil, boolPtr(true)} {
		fx.tracker.reset()
		pending, err := fx.tiered.ListMessagesByState(
			core.MessageHistoryQuery{CallerSession: fx.alice, Limit: 20},
			[]core.DeliveryState{core.DeliveryStatePending},
			override,
		)
		if err != nil {
			t.Fatalf("ListMessagesByState(pending, override=%v): %v", override, err)
		}
		if len(pending) != 1 || pending[0].ID != fx.marPendingID {
			t.Fatalf("pending messages = %+v, want [%s]", pending, fx.marPendingID)
		}
		if opened := fx.tracker.opened(); len(opened) != 0 {
			t.Fatalf("pending-only ListMessagesByState opened archive partitions %v, want none", opened)
		}
	}

	// 2. Live-only states (pending + queued_for_peer) also open zero archive partitions.
	fx.tracker.reset()
	liveOnly, err := fx.tiered.ListMessagesByState(
		core.MessageHistoryQuery{CallerSession: fx.alice, Limit: 20},
		[]core.DeliveryState{core.DeliveryStatePending, core.DeliveryStateQueuedForPeer},
		boolPtr(true),
	)
	if err != nil {
		t.Fatalf("ListMessagesByState(live-only): %v", err)
	}
	if len(liveOnly) != 1 || liveOnly[0].ID != fx.marPendingID {
		t.Fatalf("live-only messages = %+v, want [%s]", liveOnly, fx.marPendingID)
	}
	if opened := fx.tracker.opened(); len(opened) != 0 {
		t.Fatalf("live-only ListMessagesByState opened archive partitions %v, want none", opened)
	}

	// 3. Active-sufficient Limit fast path: alice has 2 active messages in 2025-03 whose IDs
	// are strictly greater than all archived MaxIDs, so Limit=2 without SinceID opens ZERO
	// archive partitions while returning exact parity with the reference store.
	fx.tracker.reset()
	hq := core.MessageHistoryQuery{CallerSession: fx.alice, Limit: 2}
	wantLatest, err := fx.ref.ListMessages(hq)
	if err != nil {
		t.Fatalf("ref.ListMessages(limit=2): %v", err)
	}
	gotLatest, err := fx.tiered.ListMessagesWithArchive(hq, nil)
	if err != nil {
		t.Fatalf("tiered.ListMessagesWithArchive(limit=2): %v", err)
	}
	if !reflect.DeepEqual(gotLatest, wantLatest) {
		t.Fatalf("active-sufficient ListMessages mismatch:\n got=%+v\nwant=%+v", gotLatest, wantLatest)
	}
	if opened := fx.tracker.opened(); len(opened) != 0 {
		t.Fatalf("active-sufficient ListMessages opened archive partitions %v, want none", opened)
	}

	// 4. Terminal state filter (delivered) still consults archives when needed.
	fx.tracker.reset()
	delivered, err := fx.tiered.ListMessagesByState(
		core.MessageHistoryQuery{CallerSession: fx.alice, Limit: 20},
		[]core.DeliveryState{core.DeliveryStateDelivered},
		nil,
	)
	if err != nil {
		t.Fatalf("ListMessagesByState(delivered): %v", err)
	}
	if len(delivered) != 4 {
		t.Fatalf("expected 4 delivered messages across archive+active, got %d", len(delivered))
	}
	for _, m := range delivered {
		if !m.Status.IsDelivered() {
			t.Fatalf("non-delivered message %s returned by delivered filter", m.ID)
		}
	}
}

func TestTieredStaleManifestAutoRebuildsOnQueryAndGetMessage(t *testing.T) {
	fx := buildFixture(t)
	metaPath := archive.ManifestPath(fx.archiveDir, "2025-02")
	staleMetaBytes, err := os.ReadFile(metaPath)
	if err != nil {
		t.Fatalf("ReadFile(2025-02.meta.json): %v", err)
	}

	// Seal a new archived message into 2025-02 with a higher ID than febAckedID,
	// then restore the stale manifest to simulate a crash between partition and manifest renames.
	newID := mustMID(t, 999)
	newTS := mustTS(t, fx.febTime.Add(2*time.Hour))
	newMsg := core.MessageRecord{
		ID:          newID,
		FromSession: fx.alice,
		ToSession:   fx.bob,
		Body:        "crash-window-archived-message",
		Status:      core.DeliveredStatus(newTS),
		CreatedAt:   newTS,
		AckState:    core.AckStateUnacked,
	}
	if _, err := archive.NewWriter(fx.archiveDir).SealMessages([]core.MessageRecord{newMsg}); err != nil {
		t.Fatalf("SealMessages: %v", err)
	}
	if err := os.WriteFile(metaPath, staleMetaBytes, 0o600); err != nil {
		t.Fatalf("restore stale 2025-02 manifest: %v", err)
	}

	got, err := fx.tiered.GetMessage(fx.alice, newID)
	if err != nil {
		t.Fatalf("GetMessage(newID) with stale manifest: %v", err)
	}
	if got.ID != newID || got.Body != "crash-window-archived-message" {
		t.Fatalf("unexpected message after stale manifest rebuild: %+v", got)
	}
}

func TestBrokerTieredHotPathAndUnlockedArchiveDecompression(t *testing.T) {
	fx := buildFixture(t)

	var onOpenMu sync.Mutex
	var onOpenFn func(month string)
	var openedMonths []string

	reader := tiered.NewArchiveReader(fx.archiveDir, tiered.WithOnPartitionOpen(func(month string) {
		onOpenMu.Lock()
		openedMonths = append(openedMonths, month)
		fn := onOpenFn
		onOpenMu.Unlock()
		if fn != nil {
			fn(month)
		}
	}))
	ts, err := tiered.New(tiered.Options{
		Active:           fx.active,
		Archive:          reader,
		IncludeInQueries: true,
	})
	if err != nil {
		t.Fatalf("tiered.New: %v", err)
	}

	clk, err := broker.NewManualClockMillis(fx.now.Int64())
	if err != nil {
		t.Fatalf("NewManualClockMillis: %v", err)
	}
	opts := broker.DefaultBrokerOptions()
	opts.Clock = clk
	svc := broker.NewBrokerService(ts, opts)
	t.Cleanup(func() {
		_ = svc.Shutdown(context.Background())
	})

	// 1. wait_reply_seconds exit with active push subscriber must open ZERO archive partitions.
	var pushedCount atomic.Int32
	svc.PushChannels().Register(fx.alice, channels.ClaudeMcpChannel(channels.MCPNotifierFunc(func(_ context.Context, _ channels.MCPNotification) error {
		pushedCount.Add(1)
		return nil
	})))

	aliceSecret := "sec-alice"
	aliceName := fx.alice.String()
	bobName := fx.bob.String()
	replyCtx, cancelReply := context.WithTimeout(context.Background(), 40*time.Millisecond)
	defer cancelReply()

	onOpenMu.Lock()
	openedMonths = nil
	onOpenFn = nil
	onOpenMu.Unlock()

	if _, err := svc.Send(replyCtx, broker.SendMessageParams{
		FromSession:      &aliceName,
		SessionSecret:    &aliceSecret,
		ToSession:        &bobName,
		ThreadID:         strPtr("hot-path-thread"),
		Body:             "ping with wait_reply_seconds",
		WaitReplySeconds: u64Ptr(5),
	}, nil); err != nil {
		t.Fatalf("Send(wait_reply_seconds): %v", err)
	}

	onOpenMu.Lock()
	openedDuringReplyWait := slices.Clone(openedMonths)
	onOpenMu.Unlock()
	if len(openedDuringReplyWait) != 0 {
		t.Fatalf("wait_reply_seconds timeout fallback opened archive partitions %v, want none", openedDuringReplyWait)
	}

	// 2. Prove deterministically that archive decompression runs OUTSIDE BrokerService.storeMu.Lock()
	// across Query, GetMessageWithArchive, and Register(IncludeRecentMessages). Calling svc.HealthMetrics()
	// synchronously from inside onPartitionOpen would deadlock immediately if storeMu were held.
	var healthChecksInArchive atomic.Int32
	onOpenMu.Lock()
	openedMonths = nil
	onOpenFn = func(_ string) {
		if _, hmErr := svc.HealthMetrics(); hmErr != nil {
			t.Errorf("HealthMetrics inside archive decompression failed: %v", hmErr)
			return
		}
		healthChecksInArchive.Add(1)
	}
	onOpenMu.Unlock()

	// 2a. BrokerService.Query with archive partitions
	if _, err := svc.Query(context.Background(), query.MessagesQuery(query.MessageFilter{}), &fx.alice); err != nil {
		t.Fatalf("svc.Query(archive): %v", err)
	}
	if healthChecksInArchive.Load() == 0 {
		t.Fatalf("expected svc.Query to open archive partitions and invoke onPartitionOpen")
	}

	// 2b. BrokerService.GetMessageWithArchive for an archived message
	beforeGet := healthChecksInArchive.Load()
	if _, err := svc.GetMessageWithArchive(&aliceName, &aliceSecret, fx.janDeliveredID.Int64(), nil, boolPtr(true)); err != nil {
		t.Fatalf("svc.GetMessageWithArchive(janDeliveredID): %v", err)
	}
	if healthChecksInArchive.Load() <= beforeGet {
		t.Fatalf("expected svc.GetMessageWithArchive to open archive partition outside storeMu")
	}

	// 2c. BrokerService.Register with IncludeRecentMessages spanning archive
	beforeReg := healthChecksInArchive.Load()
	recentLimit := 10
	if _, err := svc.Register(context.Background(), broker.RegisterParams{
		SessionID:             &aliceName,
		Vendor:                "antigravity",
		Workspace:             "/repo/app",
		SessionSecret:         &aliceSecret,
		IncludeRecentMessages: &recentLimit,
	}, nil, nil); err != nil {
		t.Fatalf("svc.Register(IncludeRecentMessages): %v", err)
	}
	if healthChecksInArchive.Load() <= beforeReg {
		t.Fatalf("expected svc.Register(IncludeRecentMessages) to open archive partitions outside storeMu")
	}
}

func TestTieredStoreBrokerStoreContractAndEmbeddingParity(t *testing.T) {
	// Exercise the entire BrokerStore contract through embedded storage.BrokerStore
	// plus archive-aware overrides on TieredStore.
	storagetest.RunBrokerStoreContract(t, func(t *testing.T) storage.BrokerStore {
		t.Helper()
		dir := t.TempDir()
		active, err := bbolt.Open(filepath.Join(dir, "active.bbolt"), nil)
		if err != nil {
			t.Fatalf("bbolt.Open: %v", err)
		}
		t.Cleanup(func() { _ = active.Close() })
		ts, err := tiered.New(tiered.Options{
			Active:           active,
			ArchiveDir:       filepath.Join(dir, "archive"),
			IncludeInQueries: true,
		})
		if err != nil {
			t.Fatalf("tiered.New: %v", err)
		}
		return ts
	})

	// Verify overrides stay active through a storage.BrokerStore interface variable
	// and through WithUnlockedArchiveIO shallow copies.
	fx := buildFixture(t)
	var unlockedCalls atomic.Int32
	wrapped := fx.tiered.WithUnlockedArchiveIO(func(fn func() error) error {
		unlockedCalls.Add(1)
		return fn()
	})

	gotArchived, err := wrapped.GetMessage(fx.alice, fx.janDeliveredID)
	if err != nil || gotArchived.Body != "jan delivered message" {
		t.Fatalf("wrapped.GetMessage(archived): msg=%+v err=%v", gotArchived, err)
	}
	if unlockedCalls.Load() == 0 {
		t.Fatal("expected WithUnlockedArchiveIO hook to execute on archived GetMessage")
	}
	if _, err := wrapped.AckMessage(core.AckMessageInput{
		CallerSession: fx.bob,
		MessageID:     fx.febAckedID,
		Status:        core.AckStatusFinished,
		Now:           fx.now,
	}); !core.HasErrorCode(err, core.ErrCodeArchivedReadOnly) {
		t.Fatalf("wrapped.AckMessage(archived) = %v, want ErrCodeArchivedReadOnly", err)
	}
	if _, err := wrapped.RevokeMessage(fx.alice, fx.janDeliveredID, fx.now); !core.HasErrorCode(err, core.ErrCodeMessageNotRevocable) {
		t.Fatalf("wrapped.RevokeMessage(archived) = %v, want ErrCodeMessageNotRevocable", err)
	}
}
