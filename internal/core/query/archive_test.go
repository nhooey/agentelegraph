package query_test

import (
	"encoding/json"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

func TestIncludeArchiveWireCompatibility(t *testing.T) {
	t.Run("omitted field preserves nil", func(t *testing.T) {
		var q query.Query
		if err := json.Unmarshal([]byte(`{"view":"messages"}`), &q); err != nil {
			t.Fatalf("Unmarshal: %v", err)
		}
		if q.IncludeArchive != nil {
			t.Fatalf("expected nil IncludeArchive when omitted, got %v", *q.IncludeArchive)
		}
		if !q.EffectiveIncludeArchive(true) {
			t.Fatalf("expected default true when IncludeArchive is nil")
		}
		if q.EffectiveIncludeArchive(false) {
			t.Fatalf("expected default false when IncludeArchive is nil")
		}
		raw, err := json.Marshal(q)
		if err != nil {
			t.Fatalf("Marshal: %v", err)
		}
		var decoded map[string]any
		if err := json.Unmarshal(raw, &decoded); err != nil {
			t.Fatalf("Unmarshal map: %v", err)
		}
		if _, exists := decoded["include_archive"]; exists {
			t.Fatalf("expected include_archive to be omitted from JSON when nil, got %s", string(raw))
		}
	})

	t.Run("explicit override beats default", func(t *testing.T) {
		var qFalse query.Query
		if err := json.Unmarshal([]byte(`{"view":"messages","include_archive":false}`), &qFalse); err != nil {
			t.Fatalf("Unmarshal false: %v", err)
		}
		if qFalse.IncludeArchive == nil || *qFalse.IncludeArchive {
			t.Fatalf("expected explicit false")
		}
		if qFalse.EffectiveIncludeArchive(true) {
			t.Fatalf("expected explicit false to override default true")
		}

		var qTrue query.Query
		if err := json.Unmarshal([]byte(`{"view":"messages","include_archive":true}`), &qTrue); err != nil {
			t.Fatalf("Unmarshal true: %v", err)
		}
		if qTrue.IncludeArchive == nil || !*qTrue.IncludeArchive {
			t.Fatalf("expected explicit true")
		}
		if !qTrue.EffectiveIncludeArchive(false) {
			t.Fatalf("expected explicit true to override default false")
		}
	})
}

func TestIsLiveOnlyDeliveryStatesAndNeedsArchive(t *testing.T) {
	liveCases := []struct {
		name   string
		states []core.DeliveryState
		want   bool
	}{
		{"empty requests all states", nil, false},
		{"pending only", []core.DeliveryState{core.DeliveryStatePending}, true},
		{"queued_for_peer only", []core.DeliveryState{core.DeliveryStateQueuedForPeer}, true},
		{"pending and queued_for_peer", []core.DeliveryState{core.DeliveryStatePending, core.DeliveryStateQueuedForPeer}, true},
		{"delivered only", []core.DeliveryState{core.DeliveryStateDelivered}, false},
		{"revoked only", []core.DeliveryState{core.DeliveryStateRevoked}, false},
		{"mixed pending and delivered", []core.DeliveryState{core.DeliveryStatePending, core.DeliveryStateDelivered}, false},
	}
	for _, tc := range liveCases {
		t.Run(tc.name, func(t *testing.T) {
			if got := query.IsLiveOnlyDeliveryStates(tc.states); got != tc.want {
				t.Fatalf("IsLiveOnlyDeliveryStates(%v) = %v, want %v", tc.states, got, tc.want)
			}
		})
	}

	falseVal := false
	trueVal := true
	needsCases := []struct {
		name           string
		q              query.Query
		defaultInclude bool
		want           bool
	}{
		{
			name:           "sessions view never needs archive",
			q:              query.SessionsQuery(query.SessionSelector{}),
			defaultInclude: true,
			want:           false,
		},
		{
			name:           "messages view with default true",
			q:              query.MessagesQuery(query.MessageFilter{}),
			defaultInclude: true,
			want:           true,
		},
		{
			name:           "messages view with explicit false override",
			q:              query.Query{View: query.QueryViewMessages, IncludeArchive: &falseVal},
			defaultInclude: true,
			want:           false,
		},
		{
			name:           "messages view with explicit true override",
			q:              query.Query{View: query.QueryViewMessages, IncludeArchive: &trueVal},
			defaultInclude: false,
			want:           true,
		},
		{
			name: "messages view with pending-only filter skips archive",
			q: query.MessagesQuery(query.MessageFilter{
				State: []core.DeliveryState{core.DeliveryStatePending},
			}),
			defaultInclude: true,
			want:           false,
		},
		{
			name: "threads view with queued_for_peer-only filter skips archive",
			q: query.ThreadsQuery(query.MessageFilter{
				State: []core.DeliveryState{core.DeliveryStateQueuedForPeer},
			}),
			defaultInclude: true,
			want:           false,
		},
		{
			name:           "threads view with delivered filter needs archive",
			q:              query.ThreadsQuery(query.MessageFilter{State: []core.DeliveryState{core.DeliveryStateDelivered}}),
			defaultInclude: true,
			want:           true,
		},
		{
			name:           "summary counts_by_vendor skips archive",
			q:              query.SummaryQuery(query.SummaryGroupCountsByVendor),
			defaultInclude: true,
			want:           false,
		},
		{
			name:           "summary unread_by_sender skips archive",
			q:              query.SummaryQuery(query.SummaryGroupUnreadBySender),
			defaultInclude: true,
			want:           false,
		},
		{
			name:           "summary unread_by_recipient skips archive",
			q:              query.SummaryQuery(query.SummaryGroupUnreadByRecipient),
			defaultInclude: true,
			want:           false,
		},
		{
			name:           "summary counts_by_state needs archive",
			q:              query.SummaryQuery(query.SummaryGroupCountsByState),
			defaultInclude: true,
			want:           true,
		},
		{
			name: "summary counts_by_state with live-only state skips archive",
			q: query.Query{
				View: query.QueryViewSummary,
				Messages: &query.MessageFilter{
					State: []core.DeliveryState{core.DeliveryStatePending, core.DeliveryStateQueuedForPeer},
				},
			},
			defaultInclude: true,
			want:           false,
		},
	}
	for _, tc := range needsCases {
		t.Run(tc.name, func(t *testing.T) {
			if got := tc.q.NeedsArchive(tc.defaultInclude); got != tc.want {
				t.Fatalf("NeedsArchive(%v) = %v, want %v", tc.defaultInclude, got, tc.want)
			}
		})
	}
}

func TestArchiveScanBoundsFromFilter(t *testing.T) {
	now := mustTS(t, 100_000)
	after := mustTS(t, 20_000)
	before := mustTS(t, 90_000)
	since := mustMID(t, 42)
	minAge := uint64(30) // cutoff = 70_000 (< 90_000)
	maxAge := uint64(50) // cutoff = 100_000 - 50_999 = 49_001 (> 20_000)

	bounds := query.ArchiveScanBoundsFromFilter(query.MessageFilter{
		SinceID:         &since,
		CreatedAfterMs:  &after,
		CreatedBeforeMs: &before,
		MinAgeSeconds:   &minAge,
		MaxAgeSeconds:   &maxAge,
	}, now)

	if bounds.SinceID == nil || *bounds.SinceID != 42 {
		t.Fatalf("SinceID = %v, want 42", bounds.SinceID)
	}
	if bounds.MinCreatedAtMs == nil || *bounds.MinCreatedAtMs != 49_001 {
		t.Fatalf("MinCreatedAtMs = %v, want 49001", bounds.MinCreatedAtMs)
	}
	if bounds.MaxCreatedAtMs == nil || *bounds.MaxCreatedAtMs != 70_000 {
		t.Fatalf("MaxCreatedAtMs = %v, want 70000", bounds.MaxCreatedAtMs)
	}
	if bounds.IsEmpty() {
		t.Fatalf("expected non-empty bounds")
	}

	// Contradictory created_after + min_age_seconds yields empty bounds.
	lateAfter := mustTS(t, 80_000)
	emptyBounds := query.ArchiveScanBoundsFromFilter(query.MessageFilter{
		CreatedAfterMs: &lateAfter,
		MinAgeSeconds:  &minAge, // max created = 70_000 < 80_000
	}, now)
	if !emptyBounds.IsEmpty() {
		t.Fatalf("expected empty bounds when MinCreatedAtMs (%d) > MaxCreatedAtMs (%d)", *emptyBounds.MinCreatedAtMs, *emptyBounds.MaxCreatedAtMs)
	}
}
