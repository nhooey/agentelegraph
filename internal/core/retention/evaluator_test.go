package retention_test

import (
	"slices"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/retention"
)

func TestActiveStatsFromCandidatesAndFreelistImmuneWatermarks(t *testing.T) {
	nowMs := 100 * dayMs
	now := mustTS(t, nowMs)

	candidates := []retention.Candidate{
		{
			Message:   makeMessage(t, 1, "alice", "bob", nil, nowMs-5*dayMs, core.DeliveredStatus(mustTS(t, nowMs-4*dayMs)), false, core.AckStateUnacked),
			SizeBytes: 300,
		},
		{
			Message:   makeMessage(t, 2, "alice", "bob", nil, nowMs-4*dayMs, core.DeliveredStatus(mustTS(t, nowMs-3*dayMs)), false, core.AckStateUnacked),
			SizeBytes: 300,
		},
		{
			Message:   makeMessage(t, 3, "alice", "bob", nil, nowMs-3*dayMs, core.DeliveredStatus(mustTS(t, nowMs-2*dayMs)), false, core.AckStateUnacked),
			SizeBytes: 300,
		},
	}

	stats := retention.ActiveStatsFromCandidates(candidates)
	if stats.TotalBytes != 900 || stats.TotalMessages != 3 {
		t.Fatalf("ActiveStatsFromCandidates = %+v, want {TotalBytes:900 TotalMessages:3}", stats)
	}

	policy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            24 * time.Hour,
		MaxAge:            30 * 24 * time.Hour,
		MaxActiveBytes:    2000,
		MaxActiveMessages: 100,
		TargetRatio:       0.5,
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy: %v", err)
	}

	// Inflated raw database file size (e.g. 64 MiB of uncompacted freelist pages)
	// alongside the complete active candidate set must NOT trigger false byte pressure.
	bloatedRes := policy.PlanArchival(retention.PlanInput{
		Now: now,
		Active: retention.ActiveStats{
			TotalBytes:    64 << 20,
			TotalMessages: uint64(len(candidates)),
		},
		Candidates: candidates,
	})
	if len(bloatedRes.Selected) != 0 {
		t.Fatalf("expected 0 messages selected when logical bytes (900) <= max_active_bytes (2000), got %d", len(bloatedRes.Selected))
	}
	if bloatedRes.RemainingBytes != 900 {
		t.Fatalf("RemainingBytes = %d, want 900 logical bytes", bloatedRes.RemainingBytes)
	}

	// Zeroed ActiveStats defaults cleanly to logical candidate totals.
	tightPolicy, err := retention.CompilePolicy(retention.PolicySpec{
		MinAge:            24 * time.Hour,
		MaxAge:            30 * 24 * time.Hour,
		MaxActiveBytes:    800,
		MaxActiveMessages: 100,
		TargetRatio:       0.5, // target = 400 -> drain 2 oldest (600 bytes) -> 300 remaining
		Mode:              retention.ModeAny,
	})
	if err != nil {
		t.Fatalf("CompilePolicy(tight): %v", err)
	}
	zeroActiveRes := tightPolicy.PlanArchival(retention.PlanInput{
		Now:        now,
		Candidates: candidates,
	})
	gotIDs := make([]int64, len(zeroActiveRes.Selected))
	for i, sel := range zeroActiveRes.Selected {
		gotIDs[i] = sel.Message.ID.Int64()
	}
	if !slices.Equal(gotIDs, []int64{1, 2}) {
		t.Fatalf("selected IDs = %v, want [1 2]", gotIDs)
	}
	if zeroActiveRes.RemainingBytes != 300 || zeroActiveRes.ReclaimedBytes != 600 {
		t.Fatalf("accounting = remaining:%d reclaimed:%d, want remaining:300 reclaimed:600",
			zeroActiveRes.RemainingBytes, zeroActiveRes.ReclaimedBytes)
	}

	// Partial candidate slices (Active.TotalMessages > len(Candidates)) preserve caller aggregate totals.
	partialRes := tightPolicy.PlanArchival(retention.PlanInput{
		Now: now,
		Active: retention.ActiveStats{
			TotalBytes:    1200,
			TotalMessages: 5,
		},
		Candidates: candidates[:2], // 600 bytes of eligible candidates out of 1200 total
	})
	if len(partialRes.Selected) != 2 || partialRes.RemainingBytes != 600 {
		t.Fatalf("partialRes = selected:%d remainingBytes:%d, want selected:2 remainingBytes:600",
			len(partialRes.Selected), partialRes.RemainingBytes)
	}
}

func TestIsTerminalMessageExcludesInProgressVoluntaryAcks(t *testing.T) {
	oldMs := 10 * dayMs
	delivered := core.DeliveredStatus(mustTS(t, oldMs+1000))

	cases := []struct {
		name     string
		ackState core.AckState
		want     bool
	}{
		{name: "unacked is terminal", ackState: core.AckStateUnacked, want: true},
		{name: "accepted voluntary ack is non-terminal", ackState: core.AckStateAccepted, want: false},
		{name: "started voluntary ack is non-terminal", ackState: core.AckStateStarted, want: false},
		{name: "finished voluntary ack is terminal", ackState: core.AckStateFinished, want: true},
		{name: "failed voluntary ack is terminal", ackState: core.AckStateFailed, want: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			msg := makeMessage(t, 1, "alice", "bob", nil, oldMs, delivered, false, tc.ackState)
			if got := retention.IsTerminalMessage(msg); got != tc.want {
				t.Fatalf("IsTerminalMessage(!RequireAck, %s) = %v, want %v", tc.ackState, got, tc.want)
			}
		})
	}
}
