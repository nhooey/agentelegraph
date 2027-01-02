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

func encodeMessageRecord(msg core.MessageRecord) ([]byte, error) {
	raw, err := core.MarshalMessageRecordV1(msg)
	if err != nil {
		return nil, storage.NewSerializationError(err)
	}
	return raw, nil
}

func decodeMessageRecord(raw []byte) (core.MessageRecord, error) {
	msg, err := core.UnmarshalMessageRecordV1(raw)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	return msg, nil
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
