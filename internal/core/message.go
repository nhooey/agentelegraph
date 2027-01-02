package core

import (
	"encoding/json"
	"maps"
	"math"
)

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

type messageRecordWire struct {
	ID                       MessageId         `json:"id"`
	FromSession              SessionId         `json:"from_session"`
	ToSession                SessionId         `json:"to_session"`
	ThreadID                 *string           `json:"thread_id,omitempty"`
	IdempotencyKey           *IdempotencyKey   `json:"idempotency_key,omitempty"`
	Body                     string            `json:"body"`
	Metadata                 map[string]string `json:"metadata,omitempty"`
	State                    DeliveryState     `json:"state"`
	CreatedAt                TimestampMs       `json:"created_at"`
	DeliveredAt              *TimestampMs      `json:"delivered_at,omitempty"`
	RevokedAt                *TimestampMs      `json:"revoked_at,omitempty"`
	AckState                 AckState          `json:"ack_state"`
	AckUpdatedAtMs           *TimestampMs      `json:"ack_updated_at_ms,omitempty"`
	AckNote                  *string           `json:"ack_note,omitempty"`
	RequireAck               bool              `json:"require_ack"`
	AckTimeoutSeconds        *uint64           `json:"ack_timeout_seconds,omitempty"`
	AckDeadlineAtMs          *TimestampMs      `json:"ack_deadline_at_ms,omitempty"`
	DeliveryAttempts         uint32            `json:"delivery_attempts"`
	AckExpired               bool              `json:"ack_expired"`
	UnreadAlertAt            *TimestampMs      `json:"unread_alert_at,omitempty"`
	UnreadAlertSentAt        *TimestampMs      `json:"unread_alert_sent_at,omitempty"`
	AckExpiryAlertSentAt     *TimestampMs      `json:"ack_expiry_alert_sent_at,omitempty"`
	UnreadSurfacedAt         *TimestampMs      `json:"unread_surfaced_at,omitempty"`
	UnreadResolvedNotifiedAt *TimestampMs      `json:"unread_resolved_notified_at,omitempty"`
	OriginNode               *NodeId           `json:"origin_node,omitempty"`
	OriginMessageID          *MessageId        `json:"origin_message_id,omitempty"`
	EnvelopeID               *EnvelopeId       `json:"envelope_id,omitempty"`
}

// MarshalJSON serializes MessageRecord with snake_case keys and flattened delivery state/timestamps
// matching the canonical wire schema.
func (m MessageRecord) MarshalJSON() ([]byte, error) {
	wire := messageRecordWire{
		ID:                       m.ID,
		FromSession:              m.FromSession,
		ToSession:                m.ToSession,
		ThreadID:                 m.ThreadID,
		IdempotencyKey:           m.IdempotencyKey,
		Body:                     m.Body,
		Metadata:                 m.Metadata,
		State:                    m.Status.State(),
		CreatedAt:                m.CreatedAt,
		DeliveredAt:              m.Status.DeliveredAt(),
		RevokedAt:                m.Status.RevokedAt(),
		AckState:                 m.AckState,
		AckUpdatedAtMs:           m.AckUpdatedAtMs,
		AckNote:                  m.AckNote,
		RequireAck:               m.RequireAck,
		AckTimeoutSeconds:        m.AckTimeoutSeconds,
		AckDeadlineAtMs:          m.AckDeadlineAtMs,
		DeliveryAttempts:         m.DeliveryAttempts,
		AckExpired:               m.AckExpired,
		UnreadAlertAt:            m.UnreadAlertAt,
		UnreadAlertSentAt:        m.UnreadAlertSentAt,
		AckExpiryAlertSentAt:     m.AckExpiryAlertSentAt,
		UnreadSurfacedAt:         m.UnreadSurfacedAt,
		UnreadResolvedNotifiedAt: m.UnreadResolvedNotifiedAt,
		OriginNode:               m.OriginNode,
		OriginMessageID:          m.OriginMessageID,
		EnvelopeID:               m.EnvelopeID,
	}
	return json.Marshal(wire)
}

// UnmarshalJSON decodes a canonical wire MessageRecord JSON object.
func (m *MessageRecord) UnmarshalJSON(data []byte) error {
	var wire messageRecordWire
	if err := json.Unmarshal(data, &wire); err != nil {
		return err
	}
	status, err := DeliveryStatusFromParts(wire.State, wire.DeliveredAt, wire.RevokedAt)
	if err != nil {
		return err
	}
	*m = MessageRecord{
		ID:                       wire.ID,
		FromSession:              wire.FromSession,
		ToSession:                wire.ToSession,
		ThreadID:                 wire.ThreadID,
		IdempotencyKey:           wire.IdempotencyKey,
		Body:                     wire.Body,
		Metadata:                 wire.Metadata,
		Status:                   status,
		CreatedAt:                wire.CreatedAt,
		AckState:                 wire.AckState,
		AckUpdatedAtMs:           wire.AckUpdatedAtMs,
		AckNote:                  wire.AckNote,
		RequireAck:               wire.RequireAck,
		AckTimeoutSeconds:        wire.AckTimeoutSeconds,
		AckDeadlineAtMs:          wire.AckDeadlineAtMs,
		DeliveryAttempts:         wire.DeliveryAttempts,
		AckExpired:               wire.AckExpired,
		UnreadAlertAt:            wire.UnreadAlertAt,
		UnreadAlertSentAt:        wire.UnreadAlertSentAt,
		AckExpiryAlertSentAt:     wire.AckExpiryAlertSentAt,
		UnreadSurfacedAt:         wire.UnreadSurfacedAt,
		UnreadResolvedNotifiedAt: wire.UnreadResolvedNotifiedAt,
		OriginNode:               wire.OriginNode,
		OriginMessageID:          wire.OriginMessageID,
		EnvelopeID:               wire.EnvelopeID,
	}
	return nil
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

// MessageRecordPayloadV1 holds the canonical v1 JSON persistence fields shared
// across active bbolt storage and monthly archive NDJSON records (excluding the
// message ID key, which active storage tags as "id" and archives tag as "message_id").
type MessageRecordPayloadV1 struct {
	FromSession              string            `json:"from_session"`
	ToSession                string            `json:"to_session"`
	ThreadID                 *string           `json:"thread_id,omitempty"`
	IdempotencyKey           *string           `json:"idempotency_key,omitempty"`
	Body                     string            `json:"body"`
	Metadata                 map[string]string `json:"metadata,omitempty"`
	DeliveryState            string            `json:"delivery_state"`
	DeliveredAtMs            *int64            `json:"delivered_at_ms,omitempty"`
	RevokedAtMs              *int64            `json:"revoked_at_ms,omitempty"`
	CreatedAtMs              int64             `json:"created_at_ms"`
	AckState                 string            `json:"ack_state"`
	AckUpdatedAtMs           *int64            `json:"ack_updated_at_ms,omitempty"`
	AckNote                  *string           `json:"ack_note,omitempty"`
	RequireAck               bool              `json:"require_ack"`
	AckTimeoutSeconds        *uint64           `json:"ack_timeout_seconds,omitempty"`
	AckDeadlineAtMs          *int64            `json:"ack_deadline_at_ms,omitempty"`
	DeliveryAttempts         uint32            `json:"delivery_attempts"`
	AckExpired               bool              `json:"ack_expired"`
	UnreadAlertAtMs          *int64            `json:"unread_alert_at_ms,omitempty"`
	UnreadAlertSentAtMs      *int64            `json:"unread_alert_sent_at_ms,omitempty"`
	AckExpiryAlertSentAtMs   *int64            `json:"ack_expiry_alert_sent_at_ms,omitempty"`
	UnreadSurfacedAtMs       *int64            `json:"unread_surfaced_at_ms,omitempty"`
	UnreadResolvedNotifiedMs *int64            `json:"unread_resolved_notified_at_ms,omitempty"`
	OriginNode               *string           `json:"origin_node,omitempty"`
	OriginMessageID          *int64            `json:"origin_message_id,omitempty"`
	EnvelopeID               *string           `json:"envelope_id,omitempty"`
}

// NewMessageRecordPayloadV1 projects msg into its canonical v1 JSON persistence payload.
func NewMessageRecordPayloadV1(msg MessageRecord) MessageRecordPayloadV1 {
	var idemKey *string
	if msg.IdempotencyKey != nil {
		s := msg.IdempotencyKey.String()
		idemKey = &s
	}
	var originNode *string
	if msg.OriginNode != nil {
		s := msg.OriginNode.String()
		originNode = &s
	}
	var originMsgID *int64
	if msg.OriginMessageID != nil {
		v := msg.OriginMessageID.Int64()
		originMsgID = &v
	}
	var envelopeID *string
	if msg.EnvelopeID != nil {
		s := msg.EnvelopeID.String()
		envelopeID = &s
	}
	return MessageRecordPayloadV1{
		FromSession:              msg.FromSession.String(),
		ToSession:                msg.ToSession.String(),
		ThreadID:                 cloneStringPtr(msg.ThreadID),
		IdempotencyKey:           idemKey,
		Body:                     msg.Body,
		Metadata:                 cloneStringMapOrNil(msg.Metadata),
		DeliveryState:            string(msg.Status.State()),
		DeliveredAtMs:            timestampPtrToInt64Ptr(msg.Status.DeliveredAt()),
		RevokedAtMs:              timestampPtrToInt64Ptr(msg.Status.RevokedAt()),
		CreatedAtMs:              msg.CreatedAt.Int64(),
		AckState:                 string(msg.AckState),
		AckUpdatedAtMs:           timestampPtrToInt64Ptr(msg.AckUpdatedAtMs),
		AckNote:                  cloneStringPtr(msg.AckNote),
		RequireAck:               msg.RequireAck,
		AckTimeoutSeconds:        cloneUint64Ptr(msg.AckTimeoutSeconds),
		AckDeadlineAtMs:          timestampPtrToInt64Ptr(msg.AckDeadlineAtMs),
		DeliveryAttempts:         msg.DeliveryAttempts,
		AckExpired:               msg.AckExpired,
		UnreadAlertAtMs:          timestampPtrToInt64Ptr(msg.UnreadAlertAt),
		UnreadAlertSentAtMs:      timestampPtrToInt64Ptr(msg.UnreadAlertSentAt),
		AckExpiryAlertSentAtMs:   timestampPtrToInt64Ptr(msg.AckExpiryAlertSentAt),
		UnreadSurfacedAtMs:       timestampPtrToInt64Ptr(msg.UnreadSurfacedAt),
		UnreadResolvedNotifiedMs: timestampPtrToInt64Ptr(msg.UnreadResolvedNotifiedAt),
		OriginNode:               originNode,
		OriginMessageID:          originMsgID,
		EnvelopeID:               envelopeID,
	}
}

// Clone returns a deep copy of MessageRecordPayloadV1.
func (p MessageRecordPayloadV1) Clone() MessageRecordPayloadV1 {
	out := p
	out.ThreadID = cloneStringPtr(p.ThreadID)
	out.IdempotencyKey = cloneStringPtr(p.IdempotencyKey)
	out.Metadata = cloneStringMapOrNil(p.Metadata)
	out.DeliveredAtMs = cloneInt64Ptr(p.DeliveredAtMs)
	out.RevokedAtMs = cloneInt64Ptr(p.RevokedAtMs)
	out.AckUpdatedAtMs = cloneInt64Ptr(p.AckUpdatedAtMs)
	out.AckNote = cloneStringPtr(p.AckNote)
	out.AckTimeoutSeconds = cloneUint64Ptr(p.AckTimeoutSeconds)
	out.AckDeadlineAtMs = cloneInt64Ptr(p.AckDeadlineAtMs)
	out.UnreadAlertAtMs = cloneInt64Ptr(p.UnreadAlertAtMs)
	out.UnreadAlertSentAtMs = cloneInt64Ptr(p.UnreadAlertSentAtMs)
	out.AckExpiryAlertSentAtMs = cloneInt64Ptr(p.AckExpiryAlertSentAtMs)
	out.UnreadSurfacedAtMs = cloneInt64Ptr(p.UnreadSurfacedAtMs)
	out.UnreadResolvedNotifiedMs = cloneInt64Ptr(p.UnreadResolvedNotifiedMs)
	out.OriginNode = cloneStringPtr(p.OriginNode)
	out.OriginMessageID = cloneInt64Ptr(p.OriginMessageID)
	out.EnvelopeID = cloneStringPtr(p.EnvelopeID)
	return out
}

// ToMessageRecord validates and decodes p with rawID into a canonical MessageRecord.
func (p MessageRecordPayloadV1) ToMessageRecord(rawID int64) (MessageRecord, error) {
	id, err := NewMessageId(rawID)
	if err != nil {
		return MessageRecord{}, err
	}
	fromSession, err := ParseSessionId(p.FromSession)
	if err != nil {
		return MessageRecord{}, err
	}
	toSession, err := ParseSessionId(p.ToSession)
	if err != nil {
		return MessageRecord{}, err
	}
	var idemKey *IdempotencyKey
	if p.IdempotencyKey != nil {
		parsed, err := ParseIdempotencyKey(*p.IdempotencyKey)
		if err != nil {
			return MessageRecord{}, err
		}
		idemKey = &parsed
	}
	deliveryState, err := ParseDeliveryState(p.DeliveryState)
	if err != nil {
		return MessageRecord{}, err
	}
	deliveredAt, err := int64PtrToTimestampPtr(p.DeliveredAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	revokedAt, err := int64PtrToTimestampPtr(p.RevokedAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	status, err := DeliveryStatusFromParts(deliveryState, deliveredAt, revokedAt)
	if err != nil {
		return MessageRecord{}, err
	}
	createdAt, err := NewTimestampMs(p.CreatedAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	ackState, err := ParseAckState(p.AckState)
	if err != nil {
		return MessageRecord{}, err
	}
	ackUpdatedAt, err := int64PtrToTimestampPtr(p.AckUpdatedAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	ackDeadlineAt, err := int64PtrToTimestampPtr(p.AckDeadlineAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	unreadAlertAt, err := int64PtrToTimestampPtr(p.UnreadAlertAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	unreadAlertSentAt, err := int64PtrToTimestampPtr(p.UnreadAlertSentAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	ackExpiryAlertSentAt, err := int64PtrToTimestampPtr(p.AckExpiryAlertSentAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	unreadSurfacedAt, err := int64PtrToTimestampPtr(p.UnreadSurfacedAtMs)
	if err != nil {
		return MessageRecord{}, err
	}
	unreadResolvedNotifiedAt, err := int64PtrToTimestampPtr(p.UnreadResolvedNotifiedMs)
	if err != nil {
		return MessageRecord{}, err
	}
	var originNode *NodeId
	if p.OriginNode != nil {
		parsed, err := ParseNodeId(*p.OriginNode)
		if err != nil {
			return MessageRecord{}, err
		}
		originNode = &parsed
	}
	var originMsgID *MessageId
	if p.OriginMessageID != nil {
		parsed, err := NewMessageId(*p.OriginMessageID)
		if err != nil {
			return MessageRecord{}, err
		}
		originMsgID = &parsed
	}
	var envelopeID *EnvelopeId
	if p.EnvelopeID != nil {
		parsed, err := ParseEnvelopeId(*p.EnvelopeID)
		if err != nil {
			return MessageRecord{}, err
		}
		envelopeID = &parsed
	}
	return MessageRecord{
		ID:                       id,
		FromSession:              fromSession,
		ToSession:                toSession,
		ThreadID:                 cloneStringPtr(p.ThreadID),
		IdempotencyKey:           idemKey,
		Body:                     p.Body,
		Metadata:                 cloneStringMap(p.Metadata),
		Status:                   status,
		CreatedAt:                createdAt,
		AckState:                 ackState,
		AckUpdatedAtMs:           ackUpdatedAt,
		AckNote:                  cloneStringPtr(p.AckNote),
		RequireAck:               p.RequireAck,
		AckTimeoutSeconds:        cloneUint64Ptr(p.AckTimeoutSeconds),
		AckDeadlineAtMs:          ackDeadlineAt,
		DeliveryAttempts:         p.DeliveryAttempts,
		AckExpired:               p.AckExpired,
		UnreadAlertAt:            unreadAlertAt,
		UnreadAlertSentAt:        unreadAlertSentAt,
		AckExpiryAlertSentAt:     ackExpiryAlertSentAt,
		UnreadSurfacedAt:         unreadSurfacedAt,
		UnreadResolvedNotifiedAt: unreadResolvedNotifiedAt,
		OriginNode:               originNode,
		OriginMessageID:          originMsgID,
		EnvelopeID:               envelopeID,
	}, nil
}

// MessageRecordV1 is the deterministic v1 JSON persistence DTO for MessageRecord
// stored in active bbolt buckets.
type MessageRecordV1 struct {
	ID int64 `json:"id"`
	MessageRecordPayloadV1
}

// NewMessageRecordV1 projects msg into its canonical v1 JSON persistence DTO.
func NewMessageRecordV1(msg MessageRecord) MessageRecordV1 {
	return MessageRecordV1{
		ID:                     msg.ID.Int64(),
		MessageRecordPayloadV1: NewMessageRecordPayloadV1(msg),
	}
}

// ToMessageRecord validates and decodes d into a canonical MessageRecord.
func (d MessageRecordV1) ToMessageRecord() (MessageRecord, error) {
	return d.MessageRecordPayloadV1.ToMessageRecord(d.ID)
}

// MarshalMessageRecordV1 encodes msg into canonical v1 JSON persistence bytes.
func MarshalMessageRecordV1(msg MessageRecord) ([]byte, error) {
	return json.Marshal(NewMessageRecordV1(msg))
}

// UnmarshalMessageRecordV1 decodes and validates canonical v1 JSON persistence bytes.
func UnmarshalMessageRecordV1(raw []byte) (MessageRecord, error) {
	var dto MessageRecordV1
	if err := json.Unmarshal(raw, &dto); err != nil {
		return MessageRecord{}, err
	}
	return dto.ToMessageRecord()
}

func timestampPtrToInt64Ptr(p *TimestampMs) *int64 {
	if p == nil {
		return nil
	}
	v := p.Int64()
	return &v
}

func int64PtrToTimestampPtr(p *int64) (*TimestampMs, error) {
	if p == nil {
		return nil, nil
	}
	ts, err := NewTimestampMs(*p)
	if err != nil {
		return nil, err
	}
	return &ts, nil
}

func cloneInt64Ptr(p *int64) *int64 {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneStringMapOrNil(m map[string]string) map[string]string {
	if len(m) == 0 {
		return nil
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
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
