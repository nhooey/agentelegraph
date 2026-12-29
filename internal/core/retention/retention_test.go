package retention_test

import (
	"slices"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/retention"
)

const (
	hourMs = int64(time.Hour / time.Millisecond)
	dayMs  = 24 * hourMs
)

func mustSession(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func strPtr(s string) *string               { return &s }
func durPtr(d time.Duration) *time.Duration { return &d }
func u64Ptr(v uint64) *uint64               { return &v }

func mustTS(t *testing.T, ms int64) core.TimestampMs {
	t.Helper()
	ts, err := core.NewTimestampMs(ms)
	if err != nil {
		t.Fatalf("NewTimestampMs(%d): %v", ms, err)
	}
	return ts
}

func mustMsgID(t *testing.T, id int64) core.MessageId {
	t.Helper()
	mid, err := core.NewMessageId(id)
	if err != nil {
		t.Fatalf("NewMessageId(%d): %v", id, err)
	}
	return mid
}

func makeMessage(
	t *testing.T,
	id int64,
	from, to string,
	thread *string,
	createdAtMs int64,
	status core.DeliveryStatus,
	requireAck bool,
	ackState core.AckState,
) core.MessageRecord {
	t.Helper()
	return core.MessageRecord{
		ID:          mustMsgID(t, id),
		FromSession: mustSession(t, from),
		ToSession:   mustSession(t, to),
		ThreadID:    thread,
		Body:        "payload",
		Status:      status,
		CreatedAt:   mustTS(t, createdAtMs),
		RequireAck:  requireAck,
		AckState:    ackState,
	}
}

func TestIsTerminalMessageAndSessionSafetyInvariants(t *testing.T) {
	nowMs := int64(100 * dayMs)
	oldMs := int64(10 * dayMs)
	now := mustTS(t, nowMs)

	cases := []struct {
		name       string
		status     core.DeliveryStatus
		requireAck bool
		ackState   core.AckState
		want       bool
	}{
		{
			name:       "delivered without require_ack is terminal",
			status:     core.DeliveredStatus(mustTS(t, oldMs+1000)),
			requireAck: false,
			ackState:   core.AckStateUnacked,
			want:       true,
		},
		{
			name:       "delivered require_ack finished is terminal",
			status:     core.DeliveredStatus(mustTS(t, oldMs+1000)),
			requireAck: true,
			ackState:   core.AckStateFinished,
			want:       true,
		},
		{
			name:       "delivered require_ack failed is terminal",
			status:     core.DeliveredStatus(mustTS(t, oldMs+1000)),
			requireAck: true,
			ackState:   core.AckStateFailed,
			want:       true,
		},
		{
			name:       "revoked is terminal",
			status:     core.RevokedStatus(mustTS(t, oldMs+1000)),
			requireAck: false,
			ackState:   core.AckStateUnacked,
			want:       true,
		},
		{
			name:       "revoked with require_ack is terminal",
			status:     core.RevokedStatus(mustTS(t, oldMs+1000)),
			requireAck: true,
			ackState:   core.AckStateUnacked,
			want:       true,
		},
		{
			name:       "pending is never terminal",
			status:     core.PendingStatus(),
			requireAck: false,
			ackState:   core.AckStateUnacked,
			want:       false,
		},
		{
			name:       "queued_for_peer is never terminal",
			status:     core.QueuedForPeerStatus(),
			requireAck: false,
			ackState:   core.AckStateUnacked,
			want:       false,
		},
		{
			name:       "delivered require_ack unacked lease is never terminal",
			status:     core.DeliveredStatus(mustTS(t, oldMs+1000)),
			requireAck: true,
			ackState:   core.AckStateUnacked,
			want:       false,
		},
		{
			name:       "delivered require_ack accepted lease is never terminal",
			status:     core.DeliveredStatus(mustTS(t, oldMs+1000)),
			requireAck: true,
			ackState:   core.AckStateAccepted,
			want:       false,
		},
		{
			name:       "delivered require_ack started lease is never terminal",
			status:     core.DeliveredStatus(mustTS(t, oldMs+1000)),
			requireAck: true,
			ackState:   core.AckStateStarted,
			want:       false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			msg := makeMessage(t, 1, "alice", "bob", nil, oldMs, tc.status, tc.requireAck, tc.ackState)
			if got := retention.IsTerminalMessage(msg); got != tc.want {
				t.Fatalf("IsTerminalMessage = %v, want %v", got, tc.want)
			}
			if got := retention.IsEligibleMessage(msg, now, 24*time.Hour); got != tc.want {
				t.Fatalf("IsEligibleMessage(old) = %v, want %v", got, tc.want)
			}
		})
	}

	// Active sessions are unconditionally excluded from archival.
	sess := core.SessionRecord{
		SessionID:  mustSession(t, "active-worker"),
		LastSeenAt: now,
	}
	if retention.IsSessionArchivable(sess, now, time.Hour) {
		t.Fatalf("active session must never be archivable")
	}
}

func TestMinAgeSafetyFloorAndClockSkew(t *testing.T) {
	nowMs := int64(100 * dayMs)
	now := mustTS(t, nowMs)
	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            24 * time.Hour,
		MaxAge:            30 * 24 * time.Hour,
		MaxActiveBytes:    100,
		MaxActiveMessages: 1,
		TargetRatio:       0.5,
		Mode:              retention.ModeAny,
		Rules: []retention.RuleSpec{
			// Even an aggressive rule with when_age=1h cannot override min_age=24h.
			{WhenAge: durPtr(time.Hour)},
		},
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}

	candidates := []retention.Candidate{
		{
			Message:   makeMessage(t, 1, "a", "b", nil, nowMs-23*hourMs, core.DeliveredStatus(mustTS(t, nowMs-22*hourMs)), false, core.AckStateUnacked),
			SizeBytes: 500,
		},
		{
			// Future timestamp (clock skew): age clamps to 0, must be excluded.
			Message:   makeMessage(t, 2, "a", "b", nil, nowMs+5*hourMs, core.DeliveredStatus(mustTS(t, nowMs+5*hourMs)), false, core.AckStateUnacked),
			SizeBytes: 500,
		},
		{
			// Pending old message: non-terminal, must be excluded.
			Message:   makeMessage(t, 3, "a", "b", nil, nowMs-40*dayMs, core.PendingStatus(), false, core.AckStateUnacked),
			SizeBytes: 500,
		},
		{
			// Exactly 24h old terminal message: eligible!
			Message:   makeMessage(t, 4, "a", "b", nil, nowMs-24*hourMs, core.DeliveredStatus(mustTS(t, nowMs-23*hourMs)), false, core.AckStateUnacked),
			SizeBytes: 500,
		},
	}

	res := policy.PlanArchival(retention.PlanInput{
		Now:        now,
		Active:     retention.ActiveStats{TotalBytes: 2000, TotalMessages: 4},
		Candidates: candidates,
	})

	if res.ExcludedNonTerminal != 1 {
		t.Fatalf("ExcludedNonTerminal = %d, want 1", res.ExcludedNonTerminal)
	}
	if res.ExcludedMinAge != 2 {
		t.Fatalf("ExcludedMinAge = %d, want 2", res.ExcludedMinAge)
	}
	if len(res.Selected) != 1 || res.Selected[0].Message.ID.Int64() != 4 {
		t.Fatalf("expected only message 4 selected, got %+v", res.Selected)
	}
}

func TestModeAnyVsAllMatrix(t *testing.T) {
	nowMs := int64(100 * dayMs)
	now := mustTS(t, nowMs)

	// 4 terminal messages: two older than max_age (40d, 35d) and two younger than max_age (5d, 3d), all >= min_age (24h).
	baseCandidates := []retention.Candidate{
		{Message: makeMessage(t, 10, "a", "b", nil, nowMs-40*dayMs, core.DeliveredStatus(mustTS(t, nowMs-39*dayMs)), false, core.AckStateUnacked), SizeBytes: 100},
		{Message: makeMessage(t, 20, "a", "b", nil, nowMs-35*dayMs, core.DeliveredStatus(mustTS(t, nowMs-34*dayMs)), false, core.AckStateUnacked), SizeBytes: 100},
		{Message: makeMessage(t, 30, "a", "b", nil, nowMs-5*dayMs, core.DeliveredStatus(mustTS(t, nowMs-4*dayMs)), false, core.AckStateUnacked), SizeBytes: 100},
		{Message: makeMessage(t, 40, "a", "b", nil, nowMs-3*dayMs, core.DeliveredStatus(mustTS(t, nowMs-2*dayMs)), false, core.AckStateUnacked), SizeBytes: 100},
	}

	cases := []struct {
		name              string
		mode              retention.Mode
		activeBytes       uint64
		activeMessages    uint64
		maxActiveBytes    uint64
		maxActiveMessages uint64
		targetRatio       float64
		wantIDs           []int64
	}{
		{
			name:              "mode=any, age only (under watermarks) archives only >= max_age",
			mode:              retention.ModeAny,
			activeBytes:       400,
			activeMessages:    4,
			maxActiveBytes:    1000,
			maxActiveMessages: 10,
			targetRatio:       0.8,
			wantIDs:           []int64{10, 20},
		},
		{
			name:              "mode=all, age only (under watermarks) archives nothing",
			mode:              retention.ModeAll,
			activeBytes:       400,
			activeMessages:    4,
			maxActiveBytes:    1000,
			maxActiveMessages: 10,
			targetRatio:       0.8,
			wantIDs:           nil,
		},
		{
			name:              "mode=any, count watermark pressure drains past max_age down to target_ratio",
			mode:              retention.ModeAny,
			activeBytes:       400,
			activeMessages:    4,
			maxActiveBytes:    1000,
			maxActiveMessages: 3, // target = floor(3 * 0.5) = 1 -> drains 3 oldest (10, 20, 30) leaving 1
			targetRatio:       0.5,
			wantIDs:           []int64{10, 20, 30},
		},
		{
			name:              "mode=all, count watermark pressure drains only >= max_age messages",
			mode:              retention.ModeAll,
			activeBytes:       400,
			activeMessages:    4,
			maxActiveBytes:    1000,
			maxActiveMessages: 3, // target = 1, but only 10 and 20 are >= max_age
			targetRatio:       0.5,
			wantIDs:           []int64{10, 20},
		},
		{
			name:              "mode=all, watermark pressure stops once target_ratio reached even if more >= max_age exist",
			mode:              retention.ModeAll,
			activeBytes:       400,
			activeMessages:    4,
			maxActiveBytes:    350, // target = floor(350 * 0.9) = 315 -> draining 100 bytes reaches 300 <= 315
			maxActiveMessages: 10,
			targetRatio:       0.9,
			wantIDs:           []int64{10},
		},
		{
			name:              "mode=any, bytes watermark pressure drains oldest until <= target_ratio",
			mode:              retention.ModeAny,
			activeBytes:       400,
			activeMessages:    4,
			maxActiveBytes:    300, // target = floor(300 * 0.5) = 150 -> drains 300 bytes (10, 20, 30) -> 100 <= 150
			maxActiveMessages: 100,
			targetRatio:       0.5,
			wantIDs:           []int64{10, 20, 30},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			policy, err := retention.CompilePolicy(retention.PolicySpec{
				MinAge:            24 * time.Hour,
				MaxAge:            30 * 24 * time.Hour,
				MaxActiveBytes:    tc.maxActiveBytes,
				MaxActiveMessages: tc.maxActiveMessages,
				TargetRatio:       tc.targetRatio,
				Mode:              tc.mode,
			})
			if err != nil {
				t.Fatalf("CompilePolicy: %v", err)
			}

			res := policy.PlanArchival(retention.PlanInput{
				Now:        now,
				Active:     retention.ActiveStats{TotalBytes: tc.activeBytes, TotalMessages: tc.activeMessages},
				Candidates: baseCandidates,
			})

			gotIDs := make([]int64, len(res.Selected))
			for i, s := range res.Selected {
				gotIDs[i] = s.Message.ID.Int64()
			}
			if !slices.Equal(gotIDs, tc.wantIDs) {
				t.Fatalf("selected IDs = %v, want %v (full=%+v)", gotIDs, tc.wantIDs, res)
			}
		})
	}
}

func TestWatermarkDrainOrderIsCreatedAtAscThenIDAscWithoutMutatingInput(t *testing.T) {
	nowMs := int64(100 * dayMs)
	now := mustTS(t, nowMs)
	t1 := nowMs - 10*dayMs
	t2 := nowMs - 5*dayMs

	// Intentionally unsorted input with tie on CreatedAt (IDs 5 and 2 both at t1).
	candidates := []retention.Candidate{
		{Message: makeMessage(t, 9, "a", "b", nil, t2, core.DeliveredStatus(mustTS(t, t2+1)), false, core.AckStateUnacked), SizeBytes: 100},
		{Message: makeMessage(t, 5, "a", "b", nil, t1, core.DeliveredStatus(mustTS(t, t1+1)), false, core.AckStateUnacked), SizeBytes: 100},
		{Message: makeMessage(t, 2, "a", "b", nil, t1, core.DeliveredStatus(mustTS(t, t1+1)), false, core.AckStateUnacked), SizeBytes: 100},
		{Message: makeMessage(t, 7, "a", "b", nil, t2, core.RevokedStatus(mustTS(t, t2+1)), false, core.AckStateUnacked), SizeBytes: 100},
	}
	origOrder := []int64{9, 5, 2, 7}

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            24 * time.Hour,
		MaxAge:            30 * 24 * time.Hour,
		MaxActiveBytes:    350,
		MaxActiveMessages: 100,
		TargetRatio:       0.5, // target = 175 -> from 400 must drain 300 (3 msgs) -> remaining 100
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}

	res := policy.PlanArchival(retention.PlanInput{
		Now:        now,
		Active:     retention.ActiveStats{TotalBytes: 400, TotalMessages: 4},
		Candidates: candidates,
	})

	// Verify input slice was not mutated.
	for i, wantID := range origOrder {
		if candidates[i].Message.ID.Int64() != wantID {
			t.Fatalf("PlanArchival mutated input Candidates order at index %d", i)
		}
	}

	gotIDs := make([]int64, len(res.Selected))
	for i, s := range res.Selected {
		gotIDs[i] = s.Message.ID.Int64()
	}
	wantIDs := []int64{2, 5, 7}
	if !slices.Equal(gotIDs, wantIDs) {
		t.Fatalf("drain order = %v, want %v", gotIDs, wantIDs)
	}
	if res.RemainingBytes != 100 || res.RemainingMessages != 1 || res.ReclaimedBytes != 300 {
		t.Fatalf("unexpected accounting: remainingBytes=%d remainingMessages=%d reclaimed=%d", res.RemainingBytes, res.RemainingMessages, res.ReclaimedBytes)
	}
}

func TestDeclarativeRulesTopToBottomGlobMatching(t *testing.T) {
	nowMs := int64(100 * dayMs)
	now := mustTS(t, nowMs)

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            24 * time.Hour,
		MaxAge:            30 * 24 * time.Hour,
		MaxActiveBytes:    100000,
		MaxActiveMessages: 1000,
		TargetRatio:       0.8,
		Mode:              retention.ModeAny,
		Rules: []retention.RuleSpec{
			{
				// Rule 0: ephemeral sessions older than 2d
				MatchSession: strPtr("ephemeral-*"),
				WhenAge:      durPtr(2 * 24 * time.Hour),
			},
			{
				// Rule 1: ci threads when count > 3
				MatchThread: strPtr("ci/{build,lint}-*"),
				WhenCount:   u64Ptr(3),
			},
			{
				// Rule 2: fallback catch-all when active bytes > 500
				WhenSizeBytes: u64Ptr(500),
			},
		},
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}

	candidates := []retention.Candidate{
		{
			// Oldest: matches Rule 0 via ToSession="ephemeral-1" and age=5d
			Message:   makeMessage(t, 1, "orch", "ephemeral-1", strPtr("ci/build-42"), nowMs-5*dayMs, core.DeliveredStatus(mustTS(t, nowMs-4*dayMs)), false, core.AckStateUnacked),
			SizeBytes: 200,
		},
		{
			// Next: matches Rule 1 via MatchThread="ci/lint-9" (remaining count=4 > 3)
			Message:   makeMessage(t, 2, "alice", "bob", strPtr("ci/lint-9"), nowMs-4*dayMs, core.DeliveredStatus(mustTS(t, nowMs-3*dayMs)), false, core.AckStateUnacked),
			SizeBytes: 200,
		},
		{
			// Next: nil thread, does not match Rule 0 or Rule 1; remaining bytes=600 > 500 -> matches Rule 2
			Message:   makeMessage(t, 3, "alice", "bob", nil, nowMs-3*dayMs, core.DeliveredStatus(mustTS(t, nowMs-2*dayMs)), false, core.AckStateUnacked),
			SizeBytes: 200,
		},
		{
			// Next: remaining bytes=400 <= 500, remaining count=2 <= 3, age=2d < 30d -> NOT selected
			Message:   makeMessage(t, 4, "alice", "bob", strPtr("ci/build-99"), nowMs-2*dayMs, core.DeliveredStatus(mustTS(t, nowMs-1*dayMs)), false, core.AckStateUnacked),
			SizeBytes: 200,
		},
		{
			// Matches Rule 0 via FromSession="ephemeral-2", age=2d -> selected by Rule 0
			Message:   makeMessage(t, 5, "ephemeral-2", "orch", nil, nowMs-2*dayMs, core.DeliveredStatus(mustTS(t, nowMs-1*dayMs)), false, core.AckStateUnacked),
			SizeBytes: 200,
		},
	}

	res := policy.PlanArchival(retention.PlanInput{
		Now:        now,
		Active:     retention.ActiveStats{TotalBytes: 1000, TotalMessages: 5},
		Candidates: candidates,
	})

	if len(res.Selected) != 4 {
		t.Fatalf("expected 4 selected messages, got %d: %+v", len(res.Selected), res.Selected)
	}

	want := []struct {
		id      int64
		ruleIdx int
	}{
		{id: 1, ruleIdx: 0}, // Rule 0 wins over Rule 1 (top-to-bottom precedence)
		{id: 2, ruleIdx: 1},
		{id: 3, ruleIdx: 2},
		{id: 5, ruleIdx: 0},
	}
	for i, w := range want {
		got := res.Selected[i]
		if got.Message.ID.Int64() != w.id || got.Reason != retention.ReasonRule || got.RuleIndex != w.ruleIdx {
			t.Fatalf("selected[%d] = {ID:%d Reason:%s RuleIndex:%d}, want {ID:%d Reason:rule RuleIndex:%d}",
				i, got.Message.ID.Int64(), got.Reason, got.RuleIndex, w.id, w.ruleIdx)
		}
	}
}
