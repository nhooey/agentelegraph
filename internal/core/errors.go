// Package core provides the immutable, pure functional domain core for agentelegraph:
// validated identity value types, additive default-deny messaging policy, delivery and
// acknowledgment lifecycles, and pure BrokerState transitions returning typed DomainEvents.
package core

import (
	"errors"
	"fmt"
)

// ErrorCode classifies domain errors without relying on string matching.
type ErrorCode string

const (
	ErrCodeInvalidSessionID        ErrorCode = "invalid_session_id"
	ErrCodeInvalidNodeID           ErrorCode = "invalid_node_id"
	ErrCodeInvalidPeerAddress      ErrorCode = "invalid_peer_address"
	ErrCodeInvalidEnvelopeID       ErrorCode = "invalid_envelope_id"
	ErrCodeInvalidSessionSecret    ErrorCode = "invalid_session_secret"
	ErrCodeInvalidIdempotencyKey   ErrorCode = "invalid_idempotency_key"
	ErrCodeIdempotencyConflict     ErrorCode = "idempotency_conflict"
	ErrCodeInvalidMessageID        ErrorCode = "invalid_message_id"
	ErrCodeInvalidOutboxID         ErrorCode = "invalid_outbox_id"
	ErrCodeInvalidTimestamp        ErrorCode = "invalid_timestamp"
	ErrCodeInvalidVendor           ErrorCode = "invalid_vendor"
	ErrCodeInvalidConversationID   ErrorCode = "invalid_conversation_id"
	ErrCodeInvalidSessionMetadata  ErrorCode = "invalid_session_metadata"
	ErrCodeInvalidDeliveryState    ErrorCode = "invalid_delivery_state"
	ErrCodeInvalidAckState         ErrorCode = "invalid_ack_state"
	ErrCodeInvalidAckStatus        ErrorCode = "invalid_ack_status"
	ErrCodeInvalidAckNote          ErrorCode = "invalid_ack_note"
	ErrCodeInvalidAckTimeout       ErrorCode = "invalid_ack_timeout"
	ErrCodeInvalidAckTransition    ErrorCode = "invalid_ack_transition"
	ErrCodeUnauthorizedAck         ErrorCode = "unauthorized_ack"
	ErrCodeInvalidRegisterMode     ErrorCode = "invalid_register_mode"
	ErrCodeInvalidRecipientStatus  ErrorCode = "invalid_recipient_status"
	ErrCodeEmptyWorkspace          ErrorCode = "empty_workspace"
	ErrCodeNixStoreWorkspace       ErrorCode = "nix_store_workspace"
	ErrCodeEmptyMessageBody        ErrorCode = "empty_message_body"
	ErrCodeMessageBodyTooLarge     ErrorCode = "message_body_too_large"
	ErrCodeInvalidMessageMetadata  ErrorCode = "invalid_message_metadata"
	ErrCodeUnknownTargetSession    ErrorCode = "unknown_target_session"
	ErrCodeUnknownMessage          ErrorCode = "unknown_message"
	ErrCodeMessageNotRevocable     ErrorCode = "message_not_revocable"
	ErrCodeArchivedReadOnly        ErrorCode = "archived_read_only"
	ErrCodeUnauthorizedSession     ErrorCode = "unauthorized_session"
	ErrCodePolicyDenied            ErrorCode = "policy_denied"
	ErrCodeInvalidFederationState  ErrorCode = "invalid_federation_state"
	ErrCodeInvalidOutboxTransition ErrorCode = "invalid_outbox_transition"
	ErrCodeInvalidOutboxPayload    ErrorCode = "invalid_outbox_payload"
)

// DomainError is a typed value error returned by pure core operations.
type DomainError struct {
	Code        ErrorCode
	Message     string
	FromSession SessionId
	SessionID   SessionId
	MessageID   MessageId
}

// Error implements the error interface.
func (e *DomainError) Error() string {
	return e.Message
}

// Is enables errors.Is matching against sentinel DomainError values by Code.
func (e *DomainError) Is(target error) bool {
	var other *DomainError
	if !errors.As(target, &other) {
		return false
	}
	return e.Code == other.Code
}

// HasErrorCode reports whether err wraps a DomainError with the given ErrorCode.
func HasErrorCode(err error, code ErrorCode) bool {
	var de *DomainError
	if !errors.As(err, &de) {
		return false
	}
	return de.Code == code
}

func newDomainError(code ErrorCode, format string, args ...any) *DomainError {
	return &DomainError{
		Code:    code,
		Message: fmt.Sprintf(format, args...),
	}
}
