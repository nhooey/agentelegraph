// Package bbolt provides a pure-Go embedded key-value implementation of storage.BrokerStore
// backed by go.etcd.io/bbolt (CGO_ENABLED=0) with a pure core.BrokerState read snapshot.
package bbolt

import (
	"encoding/binary"
	"encoding/json"
	"fmt"
	"maps"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

// FormatVersion is the current on-disk bbolt schema format version stored in the meta bucket.
const FormatVersion int64 = 1

var (
	bucketMeta            = []byte("meta")
	bucketSessions        = []byte("sessions")
	bucketSessionSecrets  = []byte("session_secrets")
	bucketMessages        = []byte("messages")
	bucketMcpSessions     = []byte("mcp_sessions")
	bucketFederationIndex = []byte("federation_index")

	metaKeyFormatVersion = []byte("format_version")
	metaKeyNextMessageID = []byte("next_message_id")
)

var allBuckets = [][]byte{
	bucketMeta,
	bucketSessions,
	bucketSessionSecrets,
	bucketMessages,
	bucketMcpSessions,
	bucketFederationIndex,
}

func encodeUint64(v uint64) []byte {
	var buf [8]byte
	binary.BigEndian.PutUint64(buf[:], v)
	return buf[:]
}

func decodeUint64(b []byte) (uint64, error) {
	if len(b) != 8 {
		return 0, fmt.Errorf("expected 8 bytes for uint64, got %d", len(b))
	}
	return binary.BigEndian.Uint64(b), nil
}

func encodeMessageKey(id core.MessageId) []byte {
	return encodeUint64(uint64(id.Int64()))
}

func decodeMessageKey(b []byte) (core.MessageId, error) {
	raw, err := decodeUint64(b)
	if err != nil {
		return core.MessageId{}, err
	}
	return core.NewMessageId(int64(raw))
}

func encodeFederationKey(originNode core.NodeId, envelopeID core.EnvelopeId) []byte {
	origin := originNode.String()
	env := envelopeID.String()
	key := make([]byte, len(origin)+1+len(env))
	copy(key, origin)
	key[len(origin)] = 0
	copy(key[len(origin)+1:], env)
	return key
}

// sessionDTOv1 is the deterministic v1 JSON persistence representation of core.SessionRecord.
type sessionDTOv1 struct {
	SessionID             string            `json:"session_id"`
	Vendor                string            `json:"vendor"`
	Workspace             string            `json:"workspace"`
	Description           *string           `json:"description,omitempty"`
	ConversationID        *string           `json:"conversation_id,omitempty"`
	Metadata              map[string]string `json:"metadata,omitempty"`
	SupportsClaudeChannel bool              `json:"supports_claude_channel"`
	Mode                  string            `json:"mode"`
	RegisteredAtMs        int64             `json:"registered_at_ms"`
	LastSeenAtMs          int64             `json:"last_seen_at_ms"`
	ExitedAtMs            *int64            `json:"exited_at_ms,omitempty"`
	SessionEpoch          uint64            `json:"session_epoch"`
	Protected             bool              `json:"protected,omitempty"`
}

func encodeSessionRecord(rec core.SessionRecord, protected bool) ([]byte, error) {
	dto := sessionDTOv1{
		SessionID:             rec.SessionID.String(),
		Vendor:                rec.Vendor.String(),
		Workspace:             rec.Workspace,
		Description:           rec.Description,
		ConversationID:        rec.ConversationID,
		Metadata:              cloneStringMap(rec.Metadata),
		SupportsClaudeChannel: rec.SupportsClaudeChannel,
		Mode:                  string(rec.Mode),
		RegisteredAtMs:        rec.RegisteredAt.Int64(),
		LastSeenAtMs:          rec.LastSeenAt.Int64(),
		ExitedAtMs:            timestampPtrToInt64Ptr(rec.ExitedAt),
		SessionEpoch:          rec.SessionEpoch,
		Protected:             protected,
	}
	raw, err := json.Marshal(dto)
	if err != nil {
		return nil, storage.NewSerializationError(err)
	}
	return raw, nil
}

func decodeSessionRecord(raw []byte) (core.SessionRecord, bool, error) {
	var dto sessionDTOv1
	if err := json.Unmarshal(raw, &dto); err != nil {
		return core.SessionRecord{}, false, storage.NewSerializationError(err)
	}
	sessionID, err := core.ParseSessionId(dto.SessionID)
	if err != nil {
		return core.SessionRecord{}, false, storage.NewSerializationError(err)
	}
	vendor, err := core.ParseClientVendor(dto.Vendor)
	if err != nil {
		return core.SessionRecord{}, false, storage.NewSerializationError(err)
	}
	mode, err := core.ParseRegisterMode(dto.Mode)
	if err != nil {
		return core.SessionRecord{}, false, storage.NewSerializationError(err)
	}
	registeredAt, err := core.NewTimestampMs(dto.RegisteredAtMs)
	if err != nil {
		return core.SessionRecord{}, false, storage.NewSerializationError(err)
	}
	lastSeenAt, err := core.NewTimestampMs(dto.LastSeenAtMs)
	if err != nil {
		return core.SessionRecord{}, false, storage.NewSerializationError(err)
	}
	exitedAt, err := int64PtrToTimestampPtr(dto.ExitedAtMs)
	if err != nil {
		return core.SessionRecord{}, false, storage.NewSerializationError(err)
	}
	return core.SessionRecord{
		SessionID:             sessionID,
		Vendor:                vendor,
		Workspace:             dto.Workspace,
		Description:           dto.Description,
		ConversationID:        dto.ConversationID,
		Metadata:              cloneStringMap(dto.Metadata),
		SupportsClaudeChannel: dto.SupportsClaudeChannel,
		Mode:                  mode,
		RegisteredAt:          registeredAt,
		LastSeenAt:            lastSeenAt,
		ExitedAt:              exitedAt,
		SessionEpoch:          dto.SessionEpoch,
	}, dto.Protected, nil
}

// sessionSecretDTOv1 is the deterministic v1 JSON persistence representation of core.SessionSecret.
type sessionSecretDTOv1 struct {
	Secret string `json:"secret"`
}

func encodeSessionSecret(secret core.SessionSecret) ([]byte, error) {
	raw, err := json.Marshal(sessionSecretDTOv1{Secret: secret.Expose()})
	if err != nil {
		return nil, storage.NewSerializationError(err)
	}
	return raw, nil
}

func decodeSessionSecret(raw []byte) (core.SessionSecret, error) {
	var dto sessionSecretDTOv1
	if err := json.Unmarshal(raw, &dto); err != nil {
		return core.SessionSecret{}, storage.NewSerializationError(err)
	}
	secret, err := core.ParseSessionSecret(dto.Secret)
	if err != nil {
		return core.SessionSecret{}, storage.NewSerializationError(err)
	}
	return secret, nil
}

// messageDTOv1 is the deterministic v1 JSON persistence representation of core.MessageRecord.
type messageDTOv1 struct {
	ID                       int64             `json:"id"`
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

func encodeMessageRecord(msg core.MessageRecord) ([]byte, error) {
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
	dto := messageDTOv1{
		ID:                       msg.ID.Int64(),
		FromSession:              msg.FromSession.String(),
		ToSession:                msg.ToSession.String(),
		ThreadID:                 msg.ThreadID,
		IdempotencyKey:           idemKey,
		Body:                     msg.Body,
		Metadata:                 cloneStringMap(msg.Metadata),
		DeliveryState:            string(msg.Status.State()),
		DeliveredAtMs:            timestampPtrToInt64Ptr(msg.Status.DeliveredAt()),
		RevokedAtMs:              timestampPtrToInt64Ptr(msg.Status.RevokedAt()),
		CreatedAtMs:              msg.CreatedAt.Int64(),
		AckState:                 string(msg.AckState),
		AckUpdatedAtMs:           timestampPtrToInt64Ptr(msg.AckUpdatedAtMs),
		AckNote:                  msg.AckNote,
		RequireAck:               msg.RequireAck,
		AckTimeoutSeconds:        msg.AckTimeoutSeconds,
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
	raw, err := json.Marshal(dto)
	if err != nil {
		return nil, storage.NewSerializationError(err)
	}
	return raw, nil
}

func decodeMessageRecord(raw []byte) (core.MessageRecord, error) {
	var dto messageDTOv1
	if err := json.Unmarshal(raw, &dto); err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	id, err := core.NewMessageId(dto.ID)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	fromSession, err := core.ParseSessionId(dto.FromSession)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	toSession, err := core.ParseSessionId(dto.ToSession)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	var idemKey *core.IdempotencyKey
	if dto.IdempotencyKey != nil {
		parsed, err := core.ParseIdempotencyKey(*dto.IdempotencyKey)
		if err != nil {
			return core.MessageRecord{}, storage.NewSerializationError(err)
		}
		idemKey = &parsed
	}
	deliveryState, err := core.ParseDeliveryState(dto.DeliveryState)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	deliveredAt, err := int64PtrToTimestampPtr(dto.DeliveredAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	revokedAt, err := int64PtrToTimestampPtr(dto.RevokedAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	status, err := core.DeliveryStatusFromParts(deliveryState, deliveredAt, revokedAt)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	createdAt, err := core.NewTimestampMs(dto.CreatedAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	ackState, err := core.ParseAckState(dto.AckState)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	ackUpdatedAt, err := int64PtrToTimestampPtr(dto.AckUpdatedAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	ackDeadlineAt, err := int64PtrToTimestampPtr(dto.AckDeadlineAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	unreadAlertAt, err := int64PtrToTimestampPtr(dto.UnreadAlertAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	unreadAlertSentAt, err := int64PtrToTimestampPtr(dto.UnreadAlertSentAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	ackExpiryAlertSentAt, err := int64PtrToTimestampPtr(dto.AckExpiryAlertSentAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	unreadSurfacedAt, err := int64PtrToTimestampPtr(dto.UnreadSurfacedAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	unreadResolvedNotifiedAt, err := int64PtrToTimestampPtr(dto.UnreadResolvedNotifiedMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	var originNode *core.NodeId
	if dto.OriginNode != nil {
		parsed, err := core.ParseNodeId(*dto.OriginNode)
		if err != nil {
			return core.MessageRecord{}, storage.NewSerializationError(err)
		}
		originNode = &parsed
	}
	var originMsgID *core.MessageId
	if dto.OriginMessageID != nil {
		parsed, err := core.NewMessageId(*dto.OriginMessageID)
		if err != nil {
			return core.MessageRecord{}, storage.NewSerializationError(err)
		}
		originMsgID = &parsed
	}
	var envelopeID *core.EnvelopeId
	if dto.EnvelopeID != nil {
		parsed, err := core.ParseEnvelopeId(*dto.EnvelopeID)
		if err != nil {
			return core.MessageRecord{}, storage.NewSerializationError(err)
		}
		envelopeID = &parsed
	}
	return core.MessageRecord{
		ID:                       id,
		FromSession:              fromSession,
		ToSession:                toSession,
		ThreadID:                 dto.ThreadID,
		IdempotencyKey:           idemKey,
		Body:                     dto.Body,
		Metadata:                 cloneStringMap(dto.Metadata),
		Status:                   status,
		CreatedAt:                createdAt,
		AckState:                 ackState,
		AckUpdatedAtMs:           ackUpdatedAt,
		AckNote:                  dto.AckNote,
		RequireAck:               dto.RequireAck,
		AckTimeoutSeconds:        dto.AckTimeoutSeconds,
		AckDeadlineAtMs:          ackDeadlineAt,
		DeliveryAttempts:         dto.DeliveryAttempts,
		AckExpired:               dto.AckExpired,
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

// mcpSessionDTOv1 is the deterministic v1 JSON persistence representation of storage.StoredMcpSession.
type mcpSessionDTOv1 struct {
	McpSessionID         string  `json:"mcp_session_id"`
	InitializeParamsJSON string  `json:"initialize_params_json"`
	BoundSessionID       *string `json:"bound_session_id,omitempty"`
	SessionEpoch         uint64  `json:"session_epoch"`
	UpdatedAtMs          int64   `json:"updated_at_ms"`
}

func encodeMcpSession(s storage.StoredMcpSession) ([]byte, error) {
	var bound *string
	if s.BoundSessionID != nil {
		v := s.BoundSessionID.String()
		bound = &v
	}
	dto := mcpSessionDTOv1{
		McpSessionID:         s.McpSessionID,
		InitializeParamsJSON: s.InitializeParamsJSON,
		BoundSessionID:       bound,
		SessionEpoch:         s.SessionEpoch,
		UpdatedAtMs:          s.UpdatedAtMs.Int64(),
	}
	raw, err := json.Marshal(dto)
	if err != nil {
		return nil, storage.NewSerializationError(err)
	}
	return raw, nil
}

func decodeMcpSession(raw []byte) (storage.StoredMcpSession, error) {
	var dto mcpSessionDTOv1
	if err := json.Unmarshal(raw, &dto); err != nil {
		return storage.StoredMcpSession{}, storage.NewSerializationError(err)
	}
	var bound *core.SessionId
	if dto.BoundSessionID != nil {
		parsed, err := core.ParseSessionId(*dto.BoundSessionID)
		if err != nil {
			return storage.StoredMcpSession{}, storage.NewSerializationError(err)
		}
		bound = &parsed
	}
	updatedAt, err := core.NewTimestampMs(dto.UpdatedAtMs)
	if err != nil {
		return storage.StoredMcpSession{}, storage.NewSerializationError(err)
	}
	return storage.StoredMcpSession{
		McpSessionID:         dto.McpSessionID,
		InitializeParamsJSON: dto.InitializeParamsJSON,
		BoundSessionID:       bound,
		SessionEpoch:         dto.SessionEpoch,
		UpdatedAtMs:          updatedAt,
	}, nil
}

func timestampPtrToInt64Ptr(p *core.TimestampMs) *int64 {
	if p == nil {
		return nil
	}
	v := p.Int64()
	return &v
}

func int64PtrToTimestampPtr(p *int64) (*core.TimestampMs, error) {
	if p == nil {
		return nil, nil
	}
	ts, err := core.NewTimestampMs(*p)
	if err != nil {
		return nil, err
	}
	return &ts, nil
}

func cloneStringMap(m map[string]string) map[string]string {
	if m == nil {
		return map[string]string{}
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
}
