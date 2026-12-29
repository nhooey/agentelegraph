package natsfed

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
)

const (
	// SubjectPrefix is the canonical NATS subject prefix for all federation envelopes.
	SubjectPrefix = "ag.fed"

	// StreamFedOut is the local outbound JetStream FileStorage stream on every peer/relay node.
	StreamFedOut = "FED_OUT"

	// StreamFedRelay is the durable cross-node custody FileStorage stream on relay nodes.
	StreamFedRelay = "FED_RELAY"
)

// EnvelopeKind identifies the typed wire envelope kind carried on `ag.fed.<origin>.<target>.<kind>`.
type EnvelopeKind string

const (
	KindMessage         EnvelopeKind = "message"
	KindDeliveryReceipt EnvelopeKind = "delivery_receipt"
	KindAck             EnvelopeKind = "ack"
	KindRevoke          EnvelopeKind = "revoke"
)

// ParseEnvelopeKind validates a canonical federation envelope kind token.
func ParseEnvelopeKind(raw string) (EnvelopeKind, error) {
	switch EnvelopeKind(raw) {
	case KindMessage, KindDeliveryReceipt, KindAck, KindRevoke:
		return EnvelopeKind(raw), nil
	default:
		return "", fmt.Errorf("unsupported federation envelope kind %q", raw)
	}
}

// Envelope is the typed wire envelope serialized as JSON inside JetStream federation streams.
type Envelope struct {
	OriginNode      string          `json:"origin_node"`
	TargetNode      string          `json:"target_node"`
	EnvelopeID      string          `json:"envelope_id"`
	Kind            EnvelopeKind    `json:"kind"`
	OriginMessageID *int64          `json:"origin_message_id,omitempty"`
	CreatedAtMs     int64           `json:"created_at_ms"`
	Payload         json.RawMessage `json:"payload"`
}

// MessagePayload is the payload for KindMessage envelopes.
type MessagePayload struct {
	FromSession       string            `json:"from_session"`
	ToSession         string            `json:"to_session"`
	ThreadID          *string           `json:"thread_id,omitempty"`
	Body              string            `json:"body"`
	Metadata          map[string]string `json:"metadata,omitempty"`
	RequireAck        bool              `json:"require_ack"`
	AckTimeoutSeconds *uint64           `json:"ack_timeout_seconds,omitempty"`
}

// DeliveryReceiptPayload is the payload for KindDeliveryReceipt envelopes.
type DeliveryReceiptPayload struct {
	OriginalEnvelopeID string `json:"original_envelope_id"`
	DeliveredAtMs      int64  `json:"delivered_at_ms"`
}

// AckPayload is the payload for KindAck envelopes.
type AckPayload struct {
	OriginalEnvelopeID string  `json:"original_envelope_id"`
	Status             string  `json:"status"`
	Note               *string `json:"note,omitempty"`
	UpdatedAtMs        int64   `json:"updated_at_ms"`
	DeliveredAtMs      *int64  `json:"delivered_at_ms,omitempty"`
}

// RevokePayload is the payload for KindRevoke envelopes.
type RevokePayload struct {
	OriginalEnvelopeID string `json:"original_envelope_id"`
	RevokedAtMs        int64  `json:"revoked_at_ms"`
}

// Subject formats the canonical NATS subject `ag.fed.<origin>.<target>.<kind>`.
func Subject(origin, target core.NodeId, kind EnvelopeKind) string {
	return fmt.Sprintf("%s.%s.%s.%s", SubjectPrefix, origin.String(), target.String(), string(kind))
}

// ParseSubject parses `ag.fed.<origin>.<target>.<kind>` into validated tokens.
func ParseSubject(subject string) (core.NodeId, core.NodeId, EnvelopeKind, error) {
	parts := strings.Split(subject, ".")
	if len(parts) != 5 || parts[0] != "ag" || parts[1] != "fed" {
		return core.NodeId{}, core.NodeId{}, "", fmt.Errorf("invalid federation subject %q: expected ag.fed.<origin>.<target>.<kind>", subject)
	}
	origin, err := core.ParseNodeId(parts[2])
	if err != nil {
		return core.NodeId{}, core.NodeId{}, "", fmt.Errorf("invalid subject origin_node %q: %w", parts[2], err)
	}
	target, err := core.ParseNodeId(parts[3])
	if err != nil {
		return core.NodeId{}, core.NodeId{}, "", fmt.Errorf("invalid subject target_node %q: %w", parts[3], err)
	}
	kind, err := ParseEnvelopeKind(parts[4])
	if err != nil {
		return core.NodeId{}, core.NodeId{}, "", err
	}
	return origin, target, kind, nil
}

// MsgID formats the canonical JetStream deduplication MsgID `<origin_node>:<envelope_id>`.
func MsgID(origin core.NodeId, envelopeID core.EnvelopeId) string {
	return origin.String() + ":" + envelopeID.String()
}

// PermanentRejectionError marks an inbound envelope failure that must be immediately
// dead-lettered via Msg.Term() with zero retry loops.
type PermanentRejectionError struct {
	ReasonCode string
	Message    string
	Cause      error
}

func (e *PermanentRejectionError) Error() string {
	if e.Message != "" {
		return e.Message
	}
	if e.Cause != nil {
		return e.Cause.Error()
	}
	return e.ReasonCode
}

func (e *PermanentRejectionError) Unwrap() error {
	return e.Cause
}

func permanentReject(reasonCode, format string, args ...any) *PermanentRejectionError {
	return &PermanentRejectionError{
		ReasonCode: reasonCode,
		Message:    fmt.Sprintf(format, args...),
	}
}

// IsPermanentRejection reports whether err represents a permanent 4xx/403/anti-spoofing
// rejection that must call Msg.Term() immediately instead of retrying.
func IsPermanentRejection(err error) (string, bool) {
	if err == nil {
		return "", false
	}
	var pre *PermanentRejectionError
	if errors.As(err, &pre) {
		return pre.ReasonCode, true
	}
	var de *core.DomainError
	if errors.As(err, &de) {
		switch de.Code {
		case core.ErrCodePolicyDenied:
			return "policy_denied", true
		case core.ErrCodeInvalidSessionID:
			return "forbidden_session", true
		case core.ErrCodeInvalidMessageMetadata:
			return "forbidden_metadata", true
		case core.ErrCodeEmptyMessageBody,
			core.ErrCodeMessageBodyTooLarge,
			core.ErrCodeInvalidAckTimeout,
			core.ErrCodeInvalidAckStatus,
			core.ErrCodeInvalidAckNote,
			core.ErrCodeInvalidEnvelopeID,
			core.ErrCodeInvalidNodeID,
			core.ErrCodeInvalidTimestamp:
			return "invalid_payload", true
		case core.ErrCodeUnknownTargetSession:
			return "unknown_target_session", true
		}
	}
	return "", false
}

// ValidatedEnvelope holds parsed and subject-verified envelope headers.
type ValidatedEnvelope struct {
	OriginNode      core.NodeId
	TargetNode      core.NodeId
	EnvelopeID      core.EnvelopeId
	Kind            EnvelopeKind
	OriginMessageID *core.MessageId
	CreatedAt       core.TimestampMs
	Payload         json.RawMessage
}

// ValidateEnvelopeAgainstSubject verifies that env's fields are well-formed and match
// the NATS subject `ag.fed.<origin>.<target>.<kind>` exactly.
func ValidateEnvelopeAgainstSubject(subject string, env Envelope) (ValidatedEnvelope, error) {
	subjOrigin, subjTarget, subjKind, err := ParseSubject(subject)
	if err != nil {
		return ValidatedEnvelope{}, permanentReject("forged_subject", "%v", err)
	}
	envOrigin, err := core.ParseNodeId(env.OriginNode)
	if err != nil {
		return ValidatedEnvelope{}, permanentReject("invalid_origin_node", "invalid envelope origin_node: %v", err)
	}
	envTarget, err := core.ParseNodeId(env.TargetNode)
	if err != nil {
		return ValidatedEnvelope{}, permanentReject("invalid_target_node", "invalid envelope target_node: %v", err)
	}
	envKind, err := ParseEnvelopeKind(string(env.Kind))
	if err != nil {
		return ValidatedEnvelope{}, permanentReject("invalid_kind", "%v", err)
	}
	if envOrigin != subjOrigin {
		return ValidatedEnvelope{}, permanentReject(
			"spoofed_origin_node",
			"envelope origin_node %q does not match subject origin %q",
			envOrigin, subjOrigin,
		)
	}
	if envTarget != subjTarget {
		return ValidatedEnvelope{}, permanentReject(
			"spoofed_target_node",
			"envelope target_node %q does not match subject target %q",
			envTarget, subjTarget,
		)
	}
	if envKind != subjKind {
		return ValidatedEnvelope{}, permanentReject(
			"mismatched_kind",
			"envelope kind %q does not match subject kind %q",
			envKind, subjKind,
		)
	}
	envID, err := core.ParseEnvelopeId(env.EnvelopeID)
	if err != nil {
		return ValidatedEnvelope{}, permanentReject("invalid_envelope_id", "invalid envelope_id: %v", err)
	}
	createdAt, err := core.NewTimestampMs(env.CreatedAtMs)
	if err != nil {
		return ValidatedEnvelope{}, permanentReject("invalid_timestamp", "invalid created_at_ms: %v", err)
	}
	var originMsgID *core.MessageId
	if env.OriginMessageID != nil {
		mid, midErr := core.NewMessageId(*env.OriginMessageID)
		if midErr != nil {
			return ValidatedEnvelope{}, permanentReject("invalid_origin_message_id", "invalid origin_message_id: %v", midErr)
		}
		originMsgID = &mid
	}
	return ValidatedEnvelope{
		OriginNode:      envOrigin,
		TargetNode:      envTarget,
		EnvelopeID:      envID,
		Kind:            envKind,
		OriginMessageID: originMsgID,
		CreatedAt:       createdAt,
		Payload:         env.Payload,
	}, nil
}

// ValidateOriginAuthority enforces fail-closed origin authority for a message received from
// sourcePeer: origin cannot impersonate localNode, and origin != sourcePeer is permitted
// strictly when sourcePeer has trusted_relay: true and allow-lists origin in relay_for_nodes.
func ValidateOriginAuthority(localNode core.NodeId, sourcePeer resolvedPeer, origin core.NodeId) error {
	if origin == localNode {
		return permanentReject(
			"spoofed_origin_node",
			"peer %q attempted to impersonate local node %q",
			sourcePeer.NodeID, localNode,
		)
	}
	if origin != sourcePeer.NodeID && !sourcePeer.allowsRelayOrigin(origin) {
		return permanentReject(
			"spoofed_origin_node",
			"peer %q is not authorized to assert origin_node %q",
			sourcePeer.NodeID, origin,
		)
	}
	return nil
}
