package core

import "math"

const (
	// DefaultHistoryLimit is the default maximum number of messages returned by MessageHistory.
	DefaultHistoryLimit = 50

	// MaxHistoryLimit is the hard upper bound on messages returned by MessageHistory.
	MaxHistoryLimit = 200
)

// MessageRecord holds a durable peer-to-peer message record.
type MessageRecord struct {
	ID                       MessageId
	FromSession              SessionId
	ToSession                SessionId
	ThreadID                 *string
	IdempotencyKey           *IdempotencyKey
	Body                     string
	Metadata                 map[string]string
	Status                   DeliveryStatus
	CreatedAt                TimestampMs
	AckState                 AckState
	AckUpdatedAtMs           *TimestampMs
	AckNote                  *string
	RequireAck               bool
	AckTimeoutSeconds        *uint64
	AckDeadlineAtMs          *TimestampMs
	DeliveryAttempts         uint32
	AckExpired               bool
	UnreadAlertAt            *TimestampMs
	UnreadAlertSentAt        *TimestampMs
	AckExpiryAlertSentAt     *TimestampMs
	UnreadSurfacedAt         *TimestampMs
	UnreadResolvedNotifiedAt *TimestampMs
	OriginNode               *NodeId
	OriginMessageID          *MessageId
	EnvelopeID               *EnvelopeId
}

// Clone returns a deep copy of MessageRecord.
func (m MessageRecord) Clone() MessageRecord {
	out := m
	out.ThreadID = cloneStringPtr(m.ThreadID)
	if m.IdempotencyKey != nil {
		k := *m.IdempotencyKey
		out.IdempotencyKey = &k
	}
	out.Metadata = cloneStringMap(m.Metadata)
	out.AckUpdatedAtMs = cloneTimestampPtr(m.AckUpdatedAtMs)
	out.AckNote = cloneStringPtr(m.AckNote)
	out.AckTimeoutSeconds = cloneUint64Ptr(m.AckTimeoutSeconds)
	out.AckDeadlineAtMs = cloneTimestampPtr(m.AckDeadlineAtMs)
	out.UnreadAlertAt = cloneTimestampPtr(m.UnreadAlertAt)
	out.UnreadAlertSentAt = cloneTimestampPtr(m.UnreadAlertSentAt)
	out.AckExpiryAlertSentAt = cloneTimestampPtr(m.AckExpiryAlertSentAt)
	out.UnreadSurfacedAt = cloneTimestampPtr(m.UnreadSurfacedAt)
	out.UnreadResolvedNotifiedAt = cloneTimestampPtr(m.UnreadResolvedNotifiedAt)
	if m.OriginNode != nil {
		n := *m.OriginNode
		out.OriginNode = &n
	}
	if m.OriginMessageID != nil {
		id := *m.OriginMessageID
		out.OriginMessageID = &id
	}
	if m.EnvelopeID != nil {
		e := *m.EnvelopeID
		out.EnvelopeID = &e
	}
	return out
}

// MatchesIdempotentSend reports whether this stored record matches a retry's payload.
func (m MessageRecord) MatchesIdempotentSend(
	toSession SessionId,
	body MessageBody,
	threadID *string,
	requireAck bool,
	ackTimeoutSeconds *uint64,
) bool {
	return m.ToSession == toSession &&
		m.Body == body.String() &&
		stringPtrEqual(m.ThreadID, threadID) &&
		m.RequireAck == requireAck &&
		uint64PtrEqual(m.AckTimeoutSeconds, ackTimeoutSeconds)
}

// IsAckExpired reports whether this delivered require_ack message is expired at now.
func (m MessageRecord) IsAckExpired(now TimestampMs) bool {
	return IsAckLeaseExpired(m.Status.State(), m.RequireAck, m.AckState, m.AckDeadlineAtMs, now)
}

// WithAckExpired returns a copy of m with AckExpired projected purely against now.
func (m MessageRecord) WithAckExpired(now TimestampMs) MessageRecord {
	out := m.Clone()
	out.AckExpired = out.IsAckExpired(now)
	return out
}

// Deliver transitions a Pending record to Delivered{at}, incrementing DeliveryAttempts
// and computing AckDeadlineAtMs when RequireAck is enabled.
func (m MessageRecord) Deliver(at TimestampMs) (MessageRecord, bool) {
	status, ok := m.Status.Deliver(at)
	if !ok {
		return MessageRecord{}, false
	}
	out := m.Clone()
	out.Status = status
	out.AckDeadlineAtMs = NextAckDeadlineOnAck(DeliveryStateDelivered, out.RequireAck, out.AckTimeoutSeconds, out.AckState, at)
	if out.DeliveryAttempts < math.MaxUint32 {
		out.DeliveryAttempts++
	}
	out.AckExpired = false
	return out, true
}

// RequeueExpired transitions a Delivered record back to Pending, clearing delivery/ack lease state
// while preserving DeliveryAttempts.
func (m MessageRecord) RequeueExpired() (MessageRecord, bool) {
	status, ok := m.Status.RequeueExpired()
	if !ok {
		return MessageRecord{}, false
	}
	out := m.Clone()
	out.Status = status
	out.AckState = AckStateUnacked
	out.AckUpdatedAtMs = nil
	out.AckNote = nil
	out.AckDeadlineAtMs = nil
	out.AckExpired = false
	out.AckExpiryAlertSentAt = nil
	return out, true
}

// SendMessageInput is the pure input to BrokerState.SendMessage.
type SendMessageInput struct {
	FromSession       SessionId
	ToSession         SessionId
	ThreadID          *string
	IdempotencyKey    *IdempotencyKey
	Body              string
	Metadata          map[string]string
	RequireAck        bool
	AckTimeoutSeconds *uint64
	UnreadAlertAt     *TimestampMs
	Now               TimestampMs
}

// AckMessageInput is the pure input to BrokerState.AckMessage.
type AckMessageInput struct {
	CallerSession SessionId
	MessageID     MessageId
	Status        AckStatus
	Note          *string
	Now           TimestampMs
}

// MessageHistoryQuery is a non-destructive conversation history query scoped to CallerSession.
type MessageHistoryQuery struct {
	CallerSession SessionId
	Peer          *SessionId
	ThreadID      *string
	SinceID       *MessageId
	Limit         int
}

// EffectiveLimit returns Limit clamped to [0, MaxHistoryLimit].
func (q MessageHistoryQuery) EffectiveLimit() int {
	if q.Limit <= 0 {
		return DefaultHistoryLimit
	}
	if q.Limit > MaxHistoryLimit {
		return MaxHistoryLimit
	}
	return q.Limit
}

// MatchesScopeAndFilters reports whether msg belongs to CallerSession and matches optional Peer/ThreadID.
func (q MessageHistoryQuery) MatchesScopeAndFilters(msg MessageRecord, normalizedThread *string) bool {
	var involves bool
	if q.Peer != nil {
		involves = (msg.FromSession == q.CallerSession && msg.ToSession == *q.Peer) ||
			(msg.FromSession == *q.Peer && msg.ToSession == q.CallerSession)
	} else {
		involves = msg.FromSession == q.CallerSession || msg.ToSession == q.CallerSession
	}
	if !involves {
		return false
	}
	if normalizedThread == nil {
		return true
	}
	return msg.ThreadID != nil && *msg.ThreadID == *normalizedThread
}

func stringPtrEqual(a, b *string) bool {
	if a == nil && b == nil {
		return true
	}
	if a == nil || b == nil {
		return false
	}
	return *a == *b
}

func uint64PtrEqual(a, b *uint64) bool {
	if a == nil && b == nil {
		return true
	}
	if a == nil || b == nil {
		return false
	}
	return *a == *b
}
