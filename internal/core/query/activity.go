package query

import (
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
)

const (
	// DefaultActivityWindowSeconds is the default lookback window for active peer conversations (1 hour).
	DefaultActivityWindowSeconds uint64 = 3_600

	// DefaultActivityLimit is the default maximum number of rows returned per section in an activity snapshot.
	DefaultActivityLimit = 50

	// MaxActivityLimit is the hard upper bound on rows returned per section in an activity snapshot.
	MaxActivityLimit = 200
)

// ActivityQuery holds read-only query parameters for projecting an ActivitySnapshot.
type ActivityQuery struct {
	WindowSeconds uint64 `json:"window_seconds"`
	WaitingOnly   bool   `json:"waiting_only"`
	Limit         int    `json:"limit"`
}

// DefaultActivityQuery returns an ActivityQuery populated with default bounds.
func DefaultActivityQuery() ActivityQuery {
	return ActivityQuery{
		WindowSeconds: DefaultActivityWindowSeconds,
		WaitingOnly:   false,
		Limit:         DefaultActivityLimit,
	}
}

// EffectiveLimit returns Limit clamped to [0, MaxActivityLimit].
func (q ActivityQuery) EffectiveLimit() int {
	if q.Limit < 0 {
		return 0
	}
	if q.Limit > MaxActivityLimit {
		return MaxActivityLimit
	}
	return q.Limit
}

// Cutoff computes the inclusive activity cutoff timestamp now - WindowSeconds (clamped at 0).
func (q ActivityQuery) Cutoff(now core.TimestampMs) core.TimestampMs {
	return now.SaturatingSubSecs(q.WindowSeconds)
}

// ConversationActivityRow is a strictly metadata-only summary of a distinct
// (from_session, to_session, thread_id) conversation with activity inside the requested window.
type ConversationActivityRow struct {
	FromSession    core.SessionId     `json:"from_session"`
	ToSession      core.SessionId     `json:"to_session"`
	ThreadID       *string            `json:"thread_id,omitempty"`
	MessageCount   int                `json:"message_count"`
	LatestStatus   core.DeliveryState `json:"latest_status"`
	LastActivityAt core.TimestampMs   `json:"last_activity_at"`
	IdleMs         uint64             `json:"idle_ms"`
}

// WaitingRequestRow is a strictly metadata-only summary of a message currently waiting
// for delivery or explicit acknowledgment.
type WaitingRequestRow struct {
	MessageID        core.MessageId       `json:"message_id"`
	FromSession      core.SessionId       `json:"from_session"`
	ToSession        core.SessionId       `json:"to_session"`
	ThreadID         *string              `json:"thread_id,omitempty"`
	DeliveryState    core.DeliveryState   `json:"delivery_state"`
	AckState         core.AckState        `json:"ack_state"`
	AckExpired       bool                 `json:"ack_expired"`
	DeliveryAttempts uint32               `json:"delivery_attempts"`
	WaitingMs        uint64               `json:"waiting_ms"`
	RecipientStatus  core.RecipientStatus `json:"recipient_status"`
}

// ActivitySnapshot is a strictly metadata-only operator snapshot of active conversations
// and waiting requests (never carrying bodies, metadata maps, or ack notes).
type ActivitySnapshot struct {
	GeneratedAt     core.TimestampMs          `json:"generated_at"`
	WindowSeconds   uint64                    `json:"window_seconds"`
	WaitingOnly     bool                      `json:"waiting_only"`
	Conversations   []ConversationActivityRow `json:"conversations"`
	WaitingRequests []WaitingRequestRow       `json:"waiting_requests"`
}

// CompareConversationActivityRows defines a deterministic total ordering for active
// conversation rows: most recent activity first, breaking equal-timestamp ties by
// from_session, to_session, and thread_id ascending (unthreaded before threaded).
func CompareConversationActivityRows(a, b ConversationActivityRow) int {
	if c := cmpInt64Desc(a.LastActivityAt.Int64(), b.LastActivityAt.Int64()); c != 0 {
		return c
	}
	if c := strings.Compare(a.FromSession.String(), b.FromSession.String()); c != 0 {
		return c
	}
	if c := strings.Compare(a.ToSession.String(), b.ToSession.String()); c != 0 {
		return c
	}
	switch {
	case a.ThreadID == nil && b.ThreadID == nil:
		return 0
	case a.ThreadID == nil:
		return -1
	case b.ThreadID == nil:
		return 1
	default:
		return strings.Compare(*a.ThreadID, *b.ThreadID)
	}
}
