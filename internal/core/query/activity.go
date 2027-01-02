package query

import (
	"slices"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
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

type convKey struct {
	from   string
	to     string
	hasThr bool
	thread string
}

type convAcc struct {
	from            core.SessionId
	to              core.SessionId
	threadID        *string
	messageCount    int
	latestStatus    core.DeliveryState
	lastActivityAt  core.TimestampMs
	latestMessageID core.MessageId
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

// EvaluateActivitySnapshot purely projects a strictly metadata-only ActivitySnapshot from state.
func EvaluateActivitySnapshot(
	state core.BrokerState,
	q ActivityQuery,
	now core.TimestampMs,
	sessionTTLSeconds uint64,
	activeListeners map[core.SessionId]struct{},
) ActivitySnapshot {
	limit := q.EffectiveLimit()
	cutoff := q.Cutoff(now)

	conversations := []ConversationActivityRow{}
	if !q.WaitingOnly && limit > 0 {
		groups := map[convKey]*convAcc{}
		for _, msg := range state.Messages {
			activityAt := MessageActivityAt(msg.CreatedAt, msg.Status, msg.AckUpdatedAtMs)
			if activityAt.Int64() < cutoff.Int64() {
				continue
			}
			key := convKey{from: msg.FromSession.String(), to: msg.ToSession.String()}
			if msg.ThreadID != nil {
				key.hasThr = true
				key.thread = *msg.ThreadID
			}
			acc, exists := groups[key]
			if !exists {
				groups[key] = &convAcc{
					from:            msg.FromSession,
					to:              msg.ToSession,
					threadID:        cloneStringPtr(msg.ThreadID),
					messageCount:    1,
					latestStatus:    msg.Status.State(),
					lastActivityAt:  activityAt,
					latestMessageID: msg.ID,
				}
				continue
			}
			acc.messageCount++
			if activityAt.Int64() > acc.lastActivityAt.Int64() ||
				(activityAt.Int64() == acc.lastActivityAt.Int64() && msg.ID.Int64() > acc.latestMessageID.Int64()) {
				acc.lastActivityAt = activityAt
				acc.latestMessageID = msg.ID
				acc.latestStatus = msg.Status.State()
			}
		}

		conversations = make([]ConversationActivityRow, 0, len(groups))
		for _, acc := range groups {
			conversations = append(conversations, ConversationActivityRow{
				FromSession:    acc.from,
				ToSession:      acc.to,
				ThreadID:       acc.threadID,
				MessageCount:   acc.messageCount,
				LatestStatus:   acc.latestStatus,
				LastActivityAt: acc.lastActivityAt,
				IdleMs:         core.ElapsedMsSince(now, acc.lastActivityAt),
			})
		}
		slices.SortFunc(conversations, CompareConversationActivityRows)
		if len(conversations) > limit {
			conversations = conversations[:limit]
		}
	}

	waiting := []WaitingRequestRow{}
	if limit > 0 {
		for _, msg := range state.Messages {
			isWaiting := msg.Status.IsPending() ||
				msg.Status.IsQueuedForPeer() ||
				(msg.Status.IsDelivered() && msg.RequireAck && !msg.AckState.IsTerminal())
			if !isWaiting {
				continue
			}
			var recipientPtr *core.SessionRecord
			if rec, ok := state.Sessions[msg.ToSession]; ok {
				r := rec
				recipientPtr = &r
			}
			_, hasListener := activeListeners[msg.ToSession]
			status := alerts.ClassifyLiveSessionStatus(recipientPtr, hasListener, now, sessionTTLSeconds)
			waiting = append(waiting, WaitingRequestRow{
				MessageID:        msg.ID,
				FromSession:      msg.FromSession,
				ToSession:        msg.ToSession,
				ThreadID:         cloneStringPtr(msg.ThreadID),
				DeliveryState:    msg.Status.State(),
				AckState:         msg.AckState,
				AckExpired:       msg.IsAckExpired(now),
				DeliveryAttempts: msg.DeliveryAttempts,
				WaitingMs:        core.ElapsedMsSince(now, msg.CreatedAt),
				RecipientStatus:  status,
			})
		}
		slices.SortFunc(waiting, func(a, b WaitingRequestRow) int {
			if c := cmpUint64Desc(a.WaitingMs, b.WaitingMs); c != 0 {
				return c
			}
			return cmpInt64Asc(a.MessageID.Int64(), b.MessageID.Int64())
		})
		if len(waiting) > limit {
			waiting = waiting[:limit]
		}
	}

	return ActivitySnapshot{
		GeneratedAt:     now,
		WindowSeconds:   q.WindowSeconds,
		WaitingOnly:     q.WaitingOnly,
		Conversations:   conversations,
		WaitingRequests: waiting,
	}
}
