package query_test

import (
	"encoding/json"
	"math"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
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

func mustTS(t *testing.T, ms int64) core.TimestampMs {
	t.Helper()
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", ms, err)
	}
	return ts
}

func mustSec(t *testing.T, raw string) core.SessionSecret {
	t.Helper()
	sec, err := core.ParseSessionSecret(raw)
	if err != nil {
		t.Fatalf("ParseSessionSecret(%q): %v", raw, err)
	}
	return sec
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

func buildFixtureState(t *testing.T) core.BrokerState {
	t.Helper()
	st := core.NewBrokerState()
	register := func(id, vendor, ws string, mode core.RegisterMode, conv *string, now int64) {
		var err error
		st, _, _, err = st.Register(core.RegisterInput{
			SessionID:         mustSID(t, id),
			Vendor:            mustVendor(t, vendor),
			Workspace:         ws,
			ConversationID:    conv,
			Mode:              mode,
			GeneratedSecret:   mustSec(t, "sec-"+id),
			SessionTTLSeconds: 300,
			Now:               mustTS(t, now),
		})
		if err != nil {
			t.Fatalf("Register(%s): %v", id, err)
		}
	}

	register("alice", "antigravity", "/repo/app", core.RegisterModeListen, strPtr("conv-a"), 10_000)
	register("bob", "claude-code", "/repo/app", core.RegisterModeOnDemand, strPtr("conv-b"), 20_000)
	register("stale-peer", "codex", "/repo/other", core.RegisterModeListen, nil, 1_000)

	// Send 3 messages: m1 (alice->bob, threaded, delivered), m2 (alice->bob, threaded, pending),
	// m3 (bob->alice, unthreaded, pending).
	var err error
	st, _, _, err = st.SendMessage(core.SendMessageInput{
		FromSession: mustSID(t, "alice"),
		ToSession:   mustSID(t, "bob"),
		ThreadID:    strPtr("review"),
		Body:        "first message",
		Now:         mustTS(t, 30_000),
	})
	if err != nil {
		t.Fatalf("SendMessage m1: %v", err)
	}
	st, _, _ = st.DrainUnread(mustSID(t, "bob"), mustTS(t, 35_000), core.DisabledRedeliveryPolicy())

	alertAt := mustTS(t, 120_000)
	st, _, _, err = st.SendMessage(core.SendMessageInput{
		FromSession:   mustSID(t, "alice"),
		ToSession:     mustSID(t, "bob"),
		ThreadID:      strPtr("review"),
		Body:          "second message",
		UnreadAlertAt: &alertAt,
		Now:           mustTS(t, 40_000),
	})
	if err != nil {
		t.Fatalf("SendMessage m2: %v", err)
	}

	st, _, _, err = st.SendMessage(core.SendMessageInput{
		FromSession: mustSID(t, "bob"),
		ToSession:   mustSID(t, "alice"),
		Body:        "reply from bob",
		Now:         mustTS(t, 50_000),
	})
	if err != nil {
		t.Fatalf("SendMessage m3: %v", err)
	}

	// Add a queued_for_peer remote outbound message (m4) directly to state.Messages.
	m4ID := mustMID(t, 4)
	st.Messages[m4ID] = core.MessageRecord{
		ID:          m4ID,
		FromSession: mustSID(t, "alice"),
		ToSession:   mustSID(t, "worker@node-b"),
		ThreadID:    strPtr("remote-sync"),
		Body:        "remote payload",
		Status:      core.QueuedForPeerStatus(),
		CreatedAt:   mustTS(t, 45_000),
		AckState:    core.AckStateUnacked,
	}
	st.NextMessageID = 5
	return st
}

func TestEvaluateSessionsFilteringAndSorting(t *testing.T) {
	st := buildFixtureState(t)
	now := mustTS(t, 60_000)
	alice := mustSID(t, "alice")
	ctx := query.NewStorageQueryContext(now, 50).
		WithCaller(&alice).
		WithActiveListeners(map[core.SessionId]struct{}{alice: {}})

	// Default selector hides stale sessions (stale-peer last_seen=1_000, age 59s > TTL 50s).
	resp, err := query.Evaluate(st, query.SessionsQuery(query.SessionSelector{}), ctx)
	if err != nil {
		t.Fatalf("Evaluate(sessions): %v", err)
	}
	if resp.View != query.QueryViewSessions || len(resp.Sessions) != 2 {
		t.Fatalf("expected 2 non-stale sessions, got %+v", resp.Sessions)
	}
	if resp.Sessions[0].SessionID != alice || resp.Sessions[0].Status != core.RecipientStatusListening || resp.Sessions[0].UnreadCount != 1 {
		t.Fatalf("unexpected alice row: %+v", resp.Sessions[0])
	}
	if resp.Sessions[1].SessionID.String() != "bob" || resp.Sessions[1].Status != core.RecipientStatusIdle || resp.Sessions[1].UnreadCount != 1 {
		t.Fatalf("unexpected bob row: %+v", resp.Sessions[1])
	}

	// Explicit status:[stale] includes stale-peer only.
	staleResp, err := query.Evaluate(st, query.SessionsQuery(query.SessionSelector{
		Status: []core.RecipientStatus{core.RecipientStatusStale},
	}), ctx)
	if err != nil {
		t.Fatalf("Evaluate(stale): %v", err)
	}
	if len(staleResp.Sessions) != 1 || staleResp.Sessions[0].SessionID.String() != "stale-peer" {
		t.Fatalf("expected only stale-peer, got %+v", staleResp.Sessions)
	}

	// Exclude self + glob workspace filter.
	filteredResp, err := query.Evaluate(st, query.SessionsQuery(query.SessionSelector{
		ExcludeSelf: boolPtr(true),
		Workspace:   strPtr("*/app"),
	}), ctx)
	if err != nil {
		t.Fatalf("Evaluate(filtered): %v", err)
	}
	if len(filteredResp.Sessions) != 1 || filteredResp.Sessions[0].SessionID.String() != "bob" {
		t.Fatalf("expected only bob, got %+v", filteredResp.Sessions)
	}
}

func TestEvaluateMessagesBodyScopingAndRedaction(t *testing.T) {
	st := buildFixtureState(t)
	now := mustTS(t, 60_000)
	alice := mustSID(t, "alice")
	bob := mustSID(t, "bob")

	// include_body=true without bound caller -> ErrCodeSessionNotBound.
	_, err := query.Evaluate(st, query.MessagesQuery(query.MessageFilter{}), query.NewStorageQueryContext(now, 300))
	if !query.HasQueryErrorCode(err, query.ErrCodeSessionNotBound) {
		t.Fatalf("expected ErrCodeSessionNotBound, got %v", err)
	}

	// include_body=false works without caller and redacts bodies/metadata.
	qMeta := query.MessagesQuery(query.MessageFilter{})
	qMeta.IncludeBody = boolPtr(false)
	qMeta.Sort = sortPtr(query.QuerySortIDAsc)
	metaResp, err := query.Evaluate(st, qMeta, query.NewStorageQueryContext(now, 300))
	if err != nil {
		t.Fatalf("Evaluate(metadata-only): %v", err)
	}
	if len(metaResp.Messages) != 4 {
		t.Fatalf("expected 4 messages, got %d", len(metaResp.Messages))
	}
	for _, m := range metaResp.Messages {
		if m.Body != nil {
			t.Fatalf("expected redacted body for message %s, got %q", m.ID, *m.Body)
		}
	}
	// Remote queued_for_peer message (m4) omits recipient_status (nil).
	if metaResp.Messages[3].RecipientStatus != nil || metaResp.Messages[3].State != core.DeliveryStateQueuedForPeer {
		t.Fatalf("expected nil recipient_status for remote queued_for_peer m4, got %+v", metaResp.Messages[3])
	}

	// include_body=true with caller=bob scopes to bob's messages (m1, m2, m3; excludes m4).
	qBob := query.MessagesQuery(query.MessageFilter{})
	qBob.Sort = sortPtr(query.QuerySortIDAsc)
	bobResp, err := query.Evaluate(st, qBob, query.NewStorageQueryContext(now, 300).WithCaller(&bob))
	if err != nil {
		t.Fatalf("Evaluate(bob): %v", err)
	}
	if len(bobResp.Messages) != 3 {
		t.Fatalf("expected 3 messages for bob, got %d", len(bobResp.Messages))
	}
	if bobResp.Messages[0].Body == nil || *bobResp.Messages[0].Body != "first message" {
		t.Fatalf("expected body on bob's m1, got %+v", bobResp.Messages[0])
	}

	// ValidateMessageBodyScope rejects explicit filters excluding caller on both sides.
	badScope := query.MessagesQuery(query.MessageFilter{
		FromSession: strPtr("bob"),
		ToSession:   strPtr("charlie"),
	})
	if err := query.ValidateMessageBodyScope(badScope, alice); !query.HasQueryErrorCode(err, query.ErrCodeUnauthorizedMessageScope) {
		t.Fatalf("expected ErrCodeUnauthorizedMessageScope, got %v", err)
	}
}

func TestEvaluateThreadsAndSummaryViews(t *testing.T) {
	st := buildFixtureState(t)
	now := mustTS(t, 60_000)
	ctx := query.NewStorageQueryContext(now, 300)

	threadsResp, err := query.Evaluate(st, query.ThreadsQuery(query.MessageFilter{}), ctx)
	if err != nil {
		t.Fatalf("Evaluate(threads): %v", err)
	}
	// Expect 3 groups: unthreaded (alice, bob) last=50_000, thread "remote-sync" last=45_000, thread "review" last=40_000.
	if len(threadsResp.Threads) != 3 {
		t.Fatalf("expected 3 thread groups, got %d: %+v", len(threadsResp.Threads), threadsResp.Threads)
	}
	if threadsResp.Threads[0].ThreadID != nil || threadsResp.Threads[0].LatestMessageID.Int64() != 3 {
		t.Fatalf("expected unthreaded latest m3 first, got %+v", threadsResp.Threads[0])
	}
	if threadsResp.Threads[1].ThreadID == nil || *threadsResp.Threads[1].ThreadID != "remote-sync" || threadsResp.Threads[1].QueuedForPeerCount != 1 {
		t.Fatalf("expected remote-sync second, got %+v", threadsResp.Threads[1])
	}
	if threadsResp.Threads[2].ThreadID == nil || *threadsResp.Threads[2].ThreadID != "review" || threadsResp.Threads[2].MessageCount != 2 || threadsResp.Threads[2].DeliveredCount != 1 || threadsResp.Threads[2].PendingCount != 1 {
		t.Fatalf("expected review thread third with 1 delivered + 1 pending, got %+v", threadsResp.Threads[2])
	}

	// Summary counts_by_state.
	sumResp, err := query.Evaluate(st, query.SummaryQuery(query.SummaryGroupCountsByState), ctx)
	if err != nil {
		t.Fatalf("Evaluate(summary): %v", err)
	}
	if len(sumResp.Summary) != 3 || sumResp.Summary[0].Key != "pending" || sumResp.Summary[0].Count != 2 {
		t.Fatalf("unexpected counts_by_state summary: %+v", sumResp.Summary)
	}

	// Summary unread_by_sender includes pending + queued_for_peer.
	unreadResp, err := query.Evaluate(st, query.SummaryQuery(query.SummaryGroupUnreadBySender), ctx)
	if err != nil {
		t.Fatalf("Evaluate(unread_by_sender): %v", err)
	}
	if len(unreadResp.Summary) != 2 || unreadResp.Summary[0].Key != "alice" || unreadResp.Summary[0].Count != 2 {
		t.Fatalf("unexpected unread_by_sender summary: %+v", unreadResp.Summary)
	}
}

func TestCallerAwarenessClosedLoopResolutionAndEnvelopeFlattening(t *testing.T) {
	st := buildFixtureState(t)
	alice := mustSID(t, "alice")
	bob := mustSID(t, "bob")
	now := mustTS(t, 60_000)

	raw := query.EvaluateCallerAwareness(st, query.CallerAwarenessRequest{
		SessionID:         alice,
		Now:               now,
		SessionTTLSeconds: 300,
		MinAgeSeconds:     0,
		MaxItems:          5,
		Order:             query.CallerAwarenessOldestFirst,
	})
	if raw.PendingOutboundTotal != 2 || raw.PendingInboundCount != 1 || len(raw.PendingOutbound) != 2 {
		t.Fatalf("unexpected raw awareness: %+v", raw)
	}
	// Oldest first: m2 (40_000) then m4 (45_000, queued_for_peer).
	if raw.PendingOutbound[0].MessageID.Int64() != 2 || raw.PendingOutbound[1].MessageID.Int64() != 4 {
		t.Fatalf("unexpected pending outbound order: %+v", raw.PendingOutbound)
	}
	if raw.PendingOutbound[1].DeliveryState != core.DeliveryStateQueuedForPeer || raw.PendingOutbound[1].RecipientStatus != nil {
		t.Fatalf("expected remote queued_for_peer item with nil status, got %+v", raw.PendingOutbound[1])
	}

	// Mark m2 as surfaced, then deliver m2 to bob, then claim resolved outbound unreads.
	st, marked := query.MarkUnreadSurfaced(st, alice, []core.MessageId{mustMID(t, 2)}, now)
	if marked != 1 {
		t.Fatalf("expected 1 message marked surfaced, got %d", marked)
	}
	st, _, _ = st.DrainUnread(bob, mustTS(t, 75_000), core.DisabledRedeliveryPolicy())

	var resolved []query.ResolvedOutboundSummary
	st, resolved = query.ClaimResolvedOutboundUnreads(st, alice, mustTS(t, 80_000))
	if len(resolved) != 1 || resolved[0].MessageID.Int64() != 2 || resolved[0].State != query.ResolvedOutboundDelivered {
		t.Fatalf("unexpected resolved outbound: %+v", resolved)
	}
	if resolved[0].WaitedSeconds == nil || *resolved[0].WaitedSeconds != 35 {
		t.Fatalf("expected waited_seconds=35, got %v", resolved[0].WaitedSeconds)
	}

	// Second claim must be empty (one-time delivery).
	_, resolvedAgain := query.ClaimResolvedOutboundUnreads(st, alice, mustTS(t, 81_000))
	if len(resolvedAgain) != 0 {
		t.Fatalf("expected empty second claim, got %+v", resolvedAgain)
	}

	// Project CallerAwareness and verify CommandEnvelope JSON flattening.
	projected := query.ProjectCallerAwareness(
		raw,
		nil,
		resolved,
		now,
		map[core.SessionId]struct{}{bob: {}},
		true,
		true,
	)
	if projected == nil || projected.PendingOutbound[0].RecipientStatus == nil || *projected.PendingOutbound[0].RecipientStatus != core.RecipientStatusListening {
		t.Fatalf("expected bob upgraded to listening, got %+v", projected)
	}
	if projected.PendingOutbound[0].UnreadAlertInSeconds == nil || *projected.PendingOutbound[0].UnreadAlertInSeconds != 60 {
		t.Fatalf("expected unread_alert_in_seconds=60, got %+v", projected.PendingOutbound[0])
	}

	type samplePayload struct {
		Status string `json:"status"`
	}
	env := query.NewCommandEnvelopeWithAwareness(samplePayload{Status: "ok"}, projected)
	encoded, err := json.Marshal(env)
	if err != nil {
		t.Fatalf("Marshal(CommandEnvelope): %v", err)
	}
	var decoded map[string]any
	if err := json.Unmarshal(encoded, &decoded); err != nil {
		t.Fatalf("Unmarshal(CommandEnvelope): %v", err)
	}
	if decoded["status"] != "ok" {
		t.Fatalf("expected flattened status=ok, got %v", decoded)
	}
	if _, hasAw := decoded["caller_awareness"]; !hasAw {
		t.Fatalf("expected caller_awareness key in flattened envelope: %s", string(encoded))
	}

	// Empty awareness collapses to nil and omits caller_awareness from JSON.
	emptyEnv := query.NewCommandEnvelopeWithAwareness(samplePayload{Status: "clean"}, &query.CallerAwareness{})
	emptyBytes, err := json.Marshal(emptyEnv)
	if err != nil {
		t.Fatalf("Marshal(empty CommandEnvelope): %v", err)
	}
	var emptyDecoded map[string]any
	if err := json.Unmarshal(emptyBytes, &emptyDecoded); err != nil {
		t.Fatalf("Unmarshal(empty): %v", err)
	}
	if _, hasAw := emptyDecoded["caller_awareness"]; hasAw {
		t.Fatalf("empty awareness must be omitted from JSON: %s", string(emptyBytes))
	}
}

func TestValidationAndAgeCutoffOverflowSafety(t *testing.T) {
	// Invalid limit.
	q := query.Query{View: query.QueryViewSessions, Limit: intPtr(0)}
	if err := q.Validate(); !query.HasQueryErrorCode(err, query.ErrCodeInvalidQueryLimit) {
		t.Fatalf("expected ErrCodeInvalidQueryLimit, got %v", err)
	}
	// group_by on non-summary view.
	gb := query.SummaryGroupCountsByState
	q2 := query.Query{View: query.QueryViewSessions, GroupBy: &gb}
	if err := q2.Validate(); !query.HasQueryErrorCode(err, query.ErrCodeInvalidQueryGroupBy) {
		t.Fatalf("expected ErrCodeInvalidQueryGroupBy, got %v", err)
	}
	// since_id with non-id_asc sort.
	since := mustMID(t, 5)
	q3 := query.MessagesQuery(query.MessageFilter{SinceID: &since})
	q3.Sort = sortPtr(query.QuerySortCreatedDesc)
	if err := q3.Validate(); !query.HasQueryErrorCode(err, query.ErrCodeInvalidQuerySort) {
		t.Fatalf("expected ErrCodeInvalidQuerySort, got %v", err)
	}
	// Age bounds min > max.
	q4 := query.MessagesQuery(query.MessageFilter{MinAgeSeconds: u64Ptr(60), MaxAgeSeconds: u64Ptr(30)})
	if err := q4.Validate(); !query.HasQueryErrorCode(err, query.ErrCodeInvalidQueryAgeBounds) {
		t.Fatalf("expected ErrCodeInvalidQueryAgeBounds, got %v", err)
	}
	// AgeCutoffMs must not clamp at 0 and must not overflow int64.
	cutoff := query.AgeCutoffMs(mustTS(t, 5_000), 10)
	if cutoff != -5_000 {
		t.Fatalf("expected -5000, got %d", cutoff)
	}
	hugeCutoff := query.AgeCutoffMs(mustTS(t, math.MaxInt64), math.MaxUint64)
	if hugeCutoff != math.MinInt64 {
		t.Fatalf("expected math.MinInt64 for huge age, got %d", hugeCutoff)
	}
}

func TestEvaluateActivitySnapshot(t *testing.T) {
	st := buildFixtureState(t)
	now := mustTS(t, 60_000)
	snap := query.EvaluateActivitySnapshot(st, query.DefaultActivityQuery(), now, 300, nil)
	if len(snap.Conversations) != 3 {
		t.Fatalf("expected 3 active conversations, got %d: %+v", len(snap.Conversations), snap.Conversations)
	}
	if len(snap.WaitingRequests) != 3 {
		t.Fatalf("expected 3 waiting requests (m2, m3, m4), got %d: %+v", len(snap.WaitingRequests), snap.WaitingRequests)
	}
	// Waiting requests sorted by WaitingMs DESC: m2 (20_000ms), m4 (15_000ms), m3 (10_000ms).
	if snap.WaitingRequests[0].MessageID.Int64() != 2 || snap.WaitingRequests[1].MessageID.Int64() != 4 || snap.WaitingRequests[2].MessageID.Int64() != 3 {
		t.Fatalf("unexpected waiting requests order: %+v", snap.WaitingRequests)
	}

	waitingOnly := query.EvaluateActivitySnapshot(st, query.ActivityQuery{
		WindowSeconds: 3600,
		WaitingOnly:   true,
		Limit:         10,
	}, now, 300, nil)
	if len(waitingOnly.Conversations) != 0 || len(waitingOnly.WaitingRequests) != 3 {
		t.Fatalf("expected waiting_only to omit conversations, got %+v", waitingOnly)
	}
}
