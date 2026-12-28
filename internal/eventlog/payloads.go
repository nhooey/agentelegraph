package eventlog

import (
	"crypto/sha256"
	"encoding/hex"
	"fmt"
)

// BodyProjection captures the redaction-safe representation of a message body.
// BodyBytes and BodySHA256 are always populated; Body is non-nil only when includeBody is true.
type BodyProjection struct {
	BodyBytes  int
	BodySHA256 string
	Body       *string
}

// ProjectBody computes byte length and lowercase hex SHA-256 digest of body,
// emitting a copy of body only when includeBody is true.
func ProjectBody(body string, includeBody bool) BodyProjection {
	sum := sha256.Sum256([]byte(body))
	proj := BodyProjection{
		BodyBytes:  len(body),
		BodySHA256: hex.EncodeToString(sum[:]),
	}
	if includeBody {
		copied := body
		proj.Body = &copied
	}
	return proj
}

// ProjectOptionalNote computes byte length and optional SHA-256/plaintext for an ack note.
// When note is nil, noteBytes is 0 and both noteSHA256 and projectedNote are nil.
func ProjectOptionalNote(note *string, includeBody bool) (int, *string, *string) {
	if note == nil {
		return 0, nil, nil
	}
	raw := *note
	sum := sha256.Sum256([]byte(raw))
	digest := hex.EncodeToString(sum[:])
	if includeBody {
		copied := raw
		return len(raw), &digest, &copied
	}
	return len(raw), &digest, nil
}

// --- Session payloads (4) ---

// SessionRegisteredData is the immutable payload for session.registered.v1.
type SessionRegisteredData struct {
	SessionID        string  `json:"session_id"`
	Vendor           string  `json:"vendor"`
	Workspace        string  `json:"workspace"`
	Mode             string  `json:"mode"`
	SessionEpoch     uint64  `json:"session_epoch"`
	IsStaticIdentity bool    `json:"is_static_identity"`
	Refreshed        bool    `json:"refreshed"`
	Description      *string `json:"description,omitempty"`
	ConversationID   *string `json:"conversation_id,omitempty"`
}

// SessionSupersededData is the immutable payload for session.superseded.v1.
type SessionSupersededData struct {
	SessionID     string `json:"session_id"`
	PreviousEpoch uint64 `json:"previous_epoch"`
	NewEpoch      uint64 `json:"new_epoch"`
	Reason        string `json:"reason"`
	Vendor        string `json:"vendor"`
	Workspace     string `json:"workspace"`
	Mode          string `json:"mode"`
}

// SessionExitedData is the immutable payload for session.exited.v1.
type SessionExitedData struct {
	SessionID    string `json:"session_id"`
	SessionEpoch uint64 `json:"session_epoch"`
	Reason       string `json:"reason"`
}

// SessionPrunedData is the immutable payload for session.pruned.v1.
type SessionPrunedData struct {
	SessionID    string `json:"session_id"`
	SessionEpoch uint64 `json:"session_epoch"`
	TTLSeconds   uint64 `json:"ttl_seconds"`
	IdleMs       uint64 `json:"idle_ms"`
}

// --- Message payloads (4) ---

// MessageSentInput provides the domain fields used to build message.sent.v1 with body projection.
type MessageSentInput struct {
	MessageID         int64
	FromSession       string
	ToSession         string
	ThreadID          *string
	RequireAck        bool
	AckTimeoutSeconds *uint64
	Deduplicated      bool
	Body              string
}

// MessageSentData is the immutable payload for message.sent.v1.
type MessageSentData struct {
	MessageID         int64   `json:"message_id"`
	FromSession       string  `json:"from_session"`
	ToSession         string  `json:"to_session"`
	ThreadID          *string `json:"thread_id,omitempty"`
	RequireAck        bool    `json:"require_ack"`
	AckTimeoutSeconds *uint64 `json:"ack_timeout_seconds,omitempty"`
	Deduplicated      bool    `json:"deduplicated"`
	BodyBytes         int     `json:"body_bytes"`
	BodySHA256        string  `json:"body_sha256"`
	Body              *string `json:"body,omitempty"`
}

// MessageDeliveredData is the immutable payload for message.delivered.v1.
type MessageDeliveredData struct {
	MessageID       int64   `json:"message_id"`
	FromSession     string  `json:"from_session"`
	ToSession       string  `json:"to_session"`
	ThreadID        *string `json:"thread_id,omitempty"`
	DeliveryAttempt uint32  `json:"delivery_attempt"`
	RequireAck      bool    `json:"require_ack"`
}

// MessageRedeliveredData is the immutable payload for message.redelivered.v1.
type MessageRedeliveredData struct {
	MessageID       int64   `json:"message_id"`
	FromSession     string  `json:"from_session"`
	ToSession       string  `json:"to_session"`
	ThreadID        *string `json:"thread_id,omitempty"`
	DeliveryAttempt uint32  `json:"delivery_attempt"`
	Reason          string  `json:"reason"`
}

// MessageRevokedData is the immutable payload for message.revoked.v1.
type MessageRevokedData struct {
	MessageID     int64   `json:"message_id"`
	FromSession   string  `json:"from_session"`
	ToSession     string  `json:"to_session"`
	ThreadID      *string `json:"thread_id,omitempty"`
	PreviousState string  `json:"previous_state"`
}

// --- Ack payload (1) ---

// AckUpdatedInput provides the domain fields used to build ack.updated.v1 with note projection.
type AckUpdatedInput struct {
	MessageID        int64
	FromSession      string
	ToSession        string
	ThreadID         *string
	PreviousAckState string
	AckState         string
	Note             *string
}

// AckUpdatedData is the immutable payload for ack.updated.v1.
type AckUpdatedData struct {
	MessageID        int64   `json:"message_id"`
	FromSession      string  `json:"from_session"`
	ToSession        string  `json:"to_session"`
	ThreadID         *string `json:"thread_id,omitempty"`
	PreviousAckState string  `json:"previous_ack_state"`
	AckState         string  `json:"ack_state"`
	NoteBytes        int     `json:"note_bytes"`
	NoteSHA256       *string `json:"note_sha256,omitempty"`
	Note             *string `json:"note,omitempty"`
}

// --- Alert payloads (2) ---

// AlertUnreadTimeoutData is the immutable payload for alert.unread_timeout.v1.
type AlertUnreadTimeoutData struct {
	MessageID          int64   `json:"message_id"`
	FromSession        string  `json:"from_session"`
	ToSession          string  `json:"to_session"`
	ThreadID           *string `json:"thread_id,omitempty"`
	NotifyAfterSeconds uint64  `json:"notify_after_seconds"`
	AgeMs              uint64  `json:"age_ms"`
}

// AlertAckExpiryData is the immutable payload for alert.ack_expiry.v1.
type AlertAckExpiryData struct {
	MessageID          int64   `json:"message_id"`
	FromSession        string  `json:"from_session"`
	ToSession          string  `json:"to_session"`
	ThreadID           *string `json:"thread_id,omitempty"`
	AckState           string  `json:"ack_state"`
	AckTimeoutSeconds  uint64  `json:"ack_timeout_seconds"`
	DeliveryAttempt    uint32  `json:"delivery_attempt"`
	RedeliveryEligible bool    `json:"redelivery_eligible"`
}

// --- Awareness payloads (2) ---

// AwarenessOutboundSurfacedData is the immutable payload for awareness.outbound_surfaced.v1.
type AwarenessOutboundSurfacedData struct {
	CallerSession      string  `json:"caller_session"`
	PendingCount       int     `json:"pending_count"`
	SurfacedMessageIDs []int64 `json:"surfaced_message_ids"`
	OldestAgeMs        uint64  `json:"oldest_age_ms"`
}

// AwarenessOutboundResolvedData is the immutable payload for awareness.outbound_resolved.v1.
type AwarenessOutboundResolvedData struct {
	CallerSession string `json:"caller_session"`
	MessageID     int64  `json:"message_id"`
	ToSession     string `json:"to_session"`
	Resolution    string `json:"resolution"`
}

// --- Policy payload (1) ---

// PolicyDeniedData is the non-disclosing immutable payload for policy.denied.v1.
// It deliberately excludes rule definitions, role names, target existence hints, and secrets.
type PolicyDeniedData struct {
	Action      string `json:"action"`
	FromSession string `json:"from_session"`
	TargetKind  string `json:"target_kind"`
	ReasonCode  string `json:"reason_code"`
	DeniedCount int    `json:"denied_count"`
}

// --- Federation payloads (5) ---

// FederationEnqueuedInput provides domain fields for federation.enqueued.v1 with body projection.
type FederationEnqueuedInput struct {
	OriginNode      string
	TargetNode      string
	ViaNode         *string
	FromSession     string
	ToSession       string
	RemoteMessageID string
	ThreadID        *string
	Body            string
}

// FederationEnqueuedData is the immutable payload for federation.enqueued.v1.
type FederationEnqueuedData struct {
	OriginNode      string  `json:"origin_node"`
	TargetNode      string  `json:"target_node"`
	ViaNode         *string `json:"via_node,omitempty"`
	FromSession     string  `json:"from_session"`
	ToSession       string  `json:"to_session"`
	RemoteMessageID string  `json:"remote_message_id"`
	ThreadID        *string `json:"thread_id,omitempty"`
	BodyBytes       int     `json:"body_bytes"`
	BodySHA256      string  `json:"body_sha256"`
	Body            *string `json:"body,omitempty"`
}

// FederationRelayedInput provides domain fields for federation.relayed.v1 with body projection.
type FederationRelayedInput struct {
	OriginNode      string
	RelayNode       string
	TargetNode      string
	FromSession     string
	ToSession       string
	RemoteMessageID string
	ThreadID        *string
	Attempt         uint32
	Body            string
}

// FederationRelayedData is the immutable payload for federation.relayed.v1.
type FederationRelayedData struct {
	OriginNode      string  `json:"origin_node"`
	RelayNode       string  `json:"relay_node"`
	TargetNode      string  `json:"target_node"`
	FromSession     string  `json:"from_session"`
	ToSession       string  `json:"to_session"`
	RemoteMessageID string  `json:"remote_message_id"`
	ThreadID        *string `json:"thread_id,omitempty"`
	Attempt         uint32  `json:"attempt"`
	BodyBytes       int     `json:"body_bytes"`
	BodySHA256      string  `json:"body_sha256"`
	Body            *string `json:"body,omitempty"`
}

// FederationIngestedInput provides domain fields for federation.ingested.v1 with body projection.
type FederationIngestedInput struct {
	OriginNode      string
	TargetNode      string
	FromSession     string
	ToSession       string
	RemoteMessageID string
	LocalMessageID  int64
	ThreadID        *string
	Deduplicated    bool
	Body            string
}

// FederationIngestedData is the immutable payload for federation.ingested.v1.
type FederationIngestedData struct {
	OriginNode      string  `json:"origin_node"`
	TargetNode      string  `json:"target_node"`
	FromSession     string  `json:"from_session"`
	ToSession       string  `json:"to_session"`
	RemoteMessageID string  `json:"remote_message_id"`
	LocalMessageID  int64   `json:"local_message_id"`
	ThreadID        *string `json:"thread_id,omitempty"`
	Deduplicated    bool    `json:"deduplicated"`
	BodyBytes       int     `json:"body_bytes"`
	BodySHA256      string  `json:"body_sha256"`
	Body            *string `json:"body,omitempty"`
}

// FederationDeadLetteredInput provides domain fields for federation.dead_lettered.v1 with body projection.
type FederationDeadLetteredInput struct {
	OriginNode      string
	TargetNode      string
	FromSession     string
	ToSession       string
	RemoteMessageID string
	ThreadID        *string
	Attempts        uint32
	ReasonCode      string
	Body            string
}

// FederationDeadLetteredData is the immutable payload for federation.dead_lettered.v1.
type FederationDeadLetteredData struct {
	OriginNode      string  `json:"origin_node"`
	TargetNode      string  `json:"target_node"`
	FromSession     string  `json:"from_session"`
	ToSession       string  `json:"to_session"`
	RemoteMessageID string  `json:"remote_message_id"`
	ThreadID        *string `json:"thread_id,omitempty"`
	Attempts        uint32  `json:"attempts"`
	ReasonCode      string  `json:"reason_code"`
	BodyBytes       int     `json:"body_bytes"`
	BodySHA256      string  `json:"body_sha256"`
	Body            *string `json:"body,omitempty"`
}

// FederationPeerRejectedData is the immutable payload for federation.peer_rejected.v1.
type FederationPeerRejectedData struct {
	PeerNode   string `json:"peer_node"`
	Direction  string `json:"direction"`
	ReasonCode string `json:"reason_code"`
}

// --- Typed Builder methods for all 19 transitions ---

func (b *Builder) SessionRegistered(data SessionRegisteredData) (Envelope, error) {
	return b.Build(TypeSessionRegistered, "session/"+data.SessionID, data)
}

func (b *Builder) SessionSuperseded(data SessionSupersededData) (Envelope, error) {
	return b.Build(TypeSessionSuperseded, "session/"+data.SessionID, data)
}

func (b *Builder) SessionExited(data SessionExitedData) (Envelope, error) {
	return b.Build(TypeSessionExited, "session/"+data.SessionID, data)
}

func (b *Builder) SessionPruned(data SessionPrunedData) (Envelope, error) {
	return b.Build(TypeSessionPruned, "session/"+data.SessionID, data)
}

func (b *Builder) MessageSent(in MessageSentInput) (Envelope, error) {
	proj := ProjectBody(in.Body, b.includeBody)
	data := MessageSentData{
		MessageID:         in.MessageID,
		FromSession:       in.FromSession,
		ToSession:         in.ToSession,
		ThreadID:          in.ThreadID,
		RequireAck:        in.RequireAck,
		AckTimeoutSeconds: in.AckTimeoutSeconds,
		Deduplicated:      in.Deduplicated,
		BodyBytes:         proj.BodyBytes,
		BodySHA256:        proj.BodySHA256,
		Body:              proj.Body,
	}
	return b.Build(TypeMessageSent, fmt.Sprintf("message/%d", in.MessageID), data)
}

func (b *Builder) MessageDelivered(data MessageDeliveredData) (Envelope, error) {
	return b.Build(TypeMessageDelivered, fmt.Sprintf("message/%d", data.MessageID), data)
}

func (b *Builder) MessageRedelivered(data MessageRedeliveredData) (Envelope, error) {
	return b.Build(TypeMessageRedelivered, fmt.Sprintf("message/%d", data.MessageID), data)
}

func (b *Builder) MessageRevoked(data MessageRevokedData) (Envelope, error) {
	return b.Build(TypeMessageRevoked, fmt.Sprintf("message/%d", data.MessageID), data)
}

func (b *Builder) AckUpdated(in AckUpdatedInput) (Envelope, error) {
	noteBytes, noteSHA, projectedNote := ProjectOptionalNote(in.Note, b.includeBody)
	data := AckUpdatedData{
		MessageID:        in.MessageID,
		FromSession:      in.FromSession,
		ToSession:        in.ToSession,
		ThreadID:         in.ThreadID,
		PreviousAckState: in.PreviousAckState,
		AckState:         in.AckState,
		NoteBytes:        noteBytes,
		NoteSHA256:       noteSHA,
		Note:             projectedNote,
	}
	return b.Build(TypeAckUpdated, fmt.Sprintf("message/%d", in.MessageID), data)
}

func (b *Builder) AlertUnreadTimeout(data AlertUnreadTimeoutData) (Envelope, error) {
	return b.Build(TypeAlertUnreadTimeout, fmt.Sprintf("message/%d", data.MessageID), data)
}

func (b *Builder) AlertAckExpiry(data AlertAckExpiryData) (Envelope, error) {
	return b.Build(TypeAlertAckExpiry, fmt.Sprintf("message/%d", data.MessageID), data)
}

func (b *Builder) AwarenessOutboundSurfaced(data AwarenessOutboundSurfacedData) (Envelope, error) {
	return b.Build(TypeAwarenessOutboundSurfaced, "session/"+data.CallerSession, data)
}

func (b *Builder) AwarenessOutboundResolved(data AwarenessOutboundResolvedData) (Envelope, error) {
	return b.Build(TypeAwarenessOutboundResolved, fmt.Sprintf("message/%d", data.MessageID), data)
}

func (b *Builder) PolicyDenied(data PolicyDeniedData) (Envelope, error) {
	return b.Build(TypePolicyDenied, "policy/"+data.FromSession, data)
}

func (b *Builder) FederationEnqueued(in FederationEnqueuedInput) (Envelope, error) {
	proj := ProjectBody(in.Body, b.includeBody)
	data := FederationEnqueuedData{
		OriginNode:      in.OriginNode,
		TargetNode:      in.TargetNode,
		ViaNode:         in.ViaNode,
		FromSession:     in.FromSession,
		ToSession:       in.ToSession,
		RemoteMessageID: in.RemoteMessageID,
		ThreadID:        in.ThreadID,
		BodyBytes:       proj.BodyBytes,
		BodySHA256:      proj.BodySHA256,
		Body:            proj.Body,
	}
	return b.Build(TypeFederationEnqueued, fmt.Sprintf("federation/%s/%s", in.OriginNode, in.RemoteMessageID), data)
}

func (b *Builder) FederationRelayed(in FederationRelayedInput) (Envelope, error) {
	proj := ProjectBody(in.Body, b.includeBody)
	data := FederationRelayedData{
		OriginNode:      in.OriginNode,
		RelayNode:       in.RelayNode,
		TargetNode:      in.TargetNode,
		FromSession:     in.FromSession,
		ToSession:       in.ToSession,
		RemoteMessageID: in.RemoteMessageID,
		ThreadID:        in.ThreadID,
		Attempt:         in.Attempt,
		BodyBytes:       proj.BodyBytes,
		BodySHA256:      proj.BodySHA256,
		Body:            proj.Body,
	}
	return b.Build(TypeFederationRelayed, fmt.Sprintf("federation/%s/%s", in.OriginNode, in.RemoteMessageID), data)
}

func (b *Builder) FederationIngested(in FederationIngestedInput) (Envelope, error) {
	proj := ProjectBody(in.Body, b.includeBody)
	data := FederationIngestedData{
		OriginNode:      in.OriginNode,
		TargetNode:      in.TargetNode,
		FromSession:     in.FromSession,
		ToSession:       in.ToSession,
		RemoteMessageID: in.RemoteMessageID,
		LocalMessageID:  in.LocalMessageID,
		ThreadID:        in.ThreadID,
		Deduplicated:    in.Deduplicated,
		BodyBytes:       proj.BodyBytes,
		BodySHA256:      proj.BodySHA256,
		Body:            proj.Body,
	}
	return b.Build(TypeFederationIngested, fmt.Sprintf("federation/%s/%s", in.OriginNode, in.RemoteMessageID), data)
}

func (b *Builder) FederationDeadLettered(in FederationDeadLetteredInput) (Envelope, error) {
	proj := ProjectBody(in.Body, b.includeBody)
	data := FederationDeadLetteredData{
		OriginNode:      in.OriginNode,
		TargetNode:      in.TargetNode,
		FromSession:     in.FromSession,
		ToSession:       in.ToSession,
		RemoteMessageID: in.RemoteMessageID,
		ThreadID:        in.ThreadID,
		Attempts:        in.Attempts,
		ReasonCode:      in.ReasonCode,
		BodyBytes:       proj.BodyBytes,
		BodySHA256:      proj.BodySHA256,
		Body:            proj.Body,
	}
	return b.Build(TypeFederationDeadLettered, fmt.Sprintf("federation/%s/%s", in.OriginNode, in.RemoteMessageID), data)
}

func (b *Builder) FederationPeerRejected(data FederationPeerRejectedData) (Envelope, error) {
	return b.Build(TypeFederationPeerRejected, "peer/"+data.PeerNode, data)
}
