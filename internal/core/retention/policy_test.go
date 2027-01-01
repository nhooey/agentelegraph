package retention_test

import (
	"slices"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/retention"
)

func TestCompilePolicyUsesCoreCompileGlobSemantics(t *testing.T) {
	nowMs := 100 * dayMs
	now := mustTS(t, nowMs)

	t.Run("wildcards match across slashes", func(t *testing.T) {
		policy, err := retention.CompilePolicy(retention.PolicySpec{
			MinAge:            24 * time.Hour,
			MaxAge:            30 * 24 * time.Hour,
			MaxActiveBytes:    100000,
			MaxActiveMessages: 1000,
			TargetRatio:       0.8,
			Mode:              retention.ModeAny,
			Rules: []retention.RuleSpec{
				{
					MatchThread: strPtr("ci/*"),
					WhenAge:     durPtr(24 * time.Hour),
				},
				{
					MatchSession: strPtr("team/?-bot"),
					WhenAge:      durPtr(24 * time.Hour),
				},
			},
		})
		if err != nil {
			t.Fatalf("CompilePolicy: %v", err)
		}

		oldMs := nowMs - 48*hourMs
		delivered := core.DeliveredStatus(mustTS(t, oldMs+1000))
		candidates := []retention.Candidate{
			{Message: makeMessage(t, 1, "alice", "bob", strPtr("ci/linux/arm64/run-1"), oldMs, delivered, false, core.AckStateUnacked), SizeBytes: 100},
			{Message: makeMessage(t, 2, "team/a-bot", "bob", strPtr("misc"), oldMs, delivered, false, core.AckStateUnacked), SizeBytes: 100},
			{Message: makeMessage(t, 3, "team/ab-bot", "bob", strPtr("misc"), oldMs, delivered, false, core.AckStateUnacked), SizeBytes: 100},
			{Message: makeMessage(t, 4, "alice", "bob", strPtr("other/ci/run"), oldMs, delivered, false, core.AckStateUnacked), SizeBytes: 100},
		}

		res := policy.PlanArchival(retention.PlanInput{
			Now:        now,
			Active:     retention.ActiveStats{TotalBytes: 400, TotalMessages: 4},
			Candidates: candidates,
		})
		gotIDs := make([]int64, len(res.Selected))
		for i, s := range res.Selected {
			gotIDs[i] = s.Message.ID.Int64()
		}
		if !slices.Equal(gotIDs, []int64{1, 2}) {
			t.Fatalf("selected IDs = %v, want [1 2]", gotIDs)
		}
	})

	t.Run("non-wildcard metacharacters match literally per core.CompileGlob", func(t *testing.T) {
		policy, err := retention.CompilePolicy(retention.PolicySpec{
			MinAge:            24 * time.Hour,
			MaxAge:            30 * 24 * time.Hour,
			MaxActiveBytes:    100000,
			MaxActiveMessages: 1000,
			TargetRatio:       0.8,
			Mode:              retention.ModeAny,
			Rules: []retention.RuleSpec{
				{
					MatchThread: strPtr("ci/{build,lint}-[0]*"),
					WhenAge:     durPtr(24 * time.Hour),
				},
			},
		})
		if err != nil {
			t.Fatalf("CompilePolicy: %v", err)
		}

		oldMs := nowMs - 48*hourMs
		delivered := core.DeliveredStatus(mustTS(t, oldMs+1000))
		candidates := []retention.Candidate{
			{Message: makeMessage(t, 1, "alice", "bob", strPtr("ci/build-01"), oldMs, delivered, false, core.AckStateUnacked), SizeBytes: 100},
			{Message: makeMessage(t, 2, "alice", "bob", strPtr("ci/{build,lint}-[0]1"), oldMs, delivered, false, core.AckStateUnacked), SizeBytes: 100},
		}

		res := policy.PlanArchival(retention.PlanInput{
			Now:        now,
			Active:     retention.ActiveStats{TotalBytes: 200, TotalMessages: 2},
			Candidates: candidates,
		})
		if len(res.Selected) != 1 || res.Selected[0].Message.ID.Int64() != 2 {
			t.Fatalf("expected only literal metacharacter thread (ID 2) to match, got %+v", res.Selected)
		}
	})

	t.Run("blank match_session or match_thread still rejected", func(t *testing.T) {
		base := retention.PolicySpec{
			MinAge:      time.Hour,
			MaxAge:      24 * time.Hour,
			TargetRatio: 0.8,
			Mode:        retention.ModeAny,
		}
		for _, rule := range []retention.RuleSpec{
			{MatchSession: strPtr("   ")},
			{MatchThread: strPtr("")},
		} {
			spec := base
			spec.Rules = []retention.RuleSpec{rule}
			if _, err := retention.CompilePolicy(spec); err == nil {
				t.Fatalf("expected error for blank glob matcher %+v", rule)
			}
		}
	})
}
