package core

import (
	"fmt"
	"math"
	"strings"
)

const (
	// BrokerSystemSessionID is the reserved system sender ID used on broker-originated alerts.
	BrokerSystemSessionID = "_broker"

	// MaxAckNoteBytes is the maximum UTF-8 byte length for optional recipient acknowledgment notes.
	MaxAckNoteBytes = 500

	// MaxAckTimeoutSeconds is the maximum allowed acknowledgment timeout in seconds (math.MaxInt64).
	MaxAckTimeoutSeconds uint64 = math.MaxInt64
)

// DeliveryState represents the delivery lifecycle state of a queued peer message.
type DeliveryState string

const (
	DeliveryStateQueuedForPeer DeliveryState = "queued_for_peer"
	DeliveryStatePending       DeliveryState = "pending"
	DeliveryStateDelivered     DeliveryState = "delivered"
	DeliveryStateRevoked       DeliveryState = "revoked"
)

// ParseDeliveryState parses a canonical delivery state string.
func ParseDeliveryState(raw string) (DeliveryState, error) {
	switch DeliveryState(raw) {
	case DeliveryStateQueuedForPeer, DeliveryStatePending, DeliveryStateDelivered, DeliveryStateRevoked:
		return DeliveryState(raw), nil
	default:
		return "", newDomainError(ErrCodeInvalidDeliveryState, "invalid delivery state: %q", raw)
	}
}

// DeliveryStatus pairs a DeliveryState with its associated transition timestamp,
// making impossible state/timestamp combinations unrepresentable.
type DeliveryStatus struct {
	state       DeliveryState
	deliveredAt *TimestampMs
	revokedAt   *TimestampMs
}

// QueuedForPeerStatus constructs a QueuedForPeer DeliveryStatus.
func QueuedForPeerStatus() DeliveryStatus {
	return DeliveryStatus{state: DeliveryStateQueuedForPeer}
}

// PendingStatus constructs a Pending DeliveryStatus.
func PendingStatus() DeliveryStatus {
	return DeliveryStatus{state: DeliveryStatePending}
}

// DeliveredStatus constructs a Delivered DeliveryStatus at timestamp at.
func DeliveredStatus(at TimestampMs) DeliveryStatus {
	ts := at
	return DeliveryStatus{state: DeliveryStateDelivered, deliveredAt: &ts}
}

// RevokedStatus constructs a Revoked DeliveryStatus at timestamp at.
func RevokedStatus(at TimestampMs) DeliveryStatus {
	ts := at
	return DeliveryStatus{state: DeliveryStateRevoked, revokedAt: &ts}
}

// DeliveryStatusFromParts reconstructs a validated DeliveryStatus from persisted columns.
func DeliveryStatusFromParts(state DeliveryState, deliveredAt, revokedAt *TimestampMs) (DeliveryStatus, error) {
	switch state {
	case DeliveryStateQueuedForPeer:
		if deliveredAt == nil && revokedAt == nil {
			return QueuedForPeerStatus(), nil
		}
	case DeliveryStatePending:
		if deliveredAt == nil && revokedAt == nil {
			return PendingStatus(), nil
		}
	case DeliveryStateDelivered:
		if deliveredAt != nil && revokedAt == nil {
			return DeliveredStatus(*deliveredAt), nil
		}
	case DeliveryStateRevoked:
		if deliveredAt == nil && revokedAt != nil {
			return RevokedStatus(*revokedAt), nil
		}
	}
	return DeliveryStatus{}, newDomainError(
		ErrCodeInvalidDeliveryState,
		"invalid delivery state: %s (delivered_at=%v, revoked_at=%v)",
		state,
		deliveredAt,
		revokedAt,
	)
}

// State returns the DeliveryState tag.
func (d DeliveryStatus) State() DeliveryState { return d.state }

// IsQueuedForPeer reports whether the status is QueuedForPeer.
func (d DeliveryStatus) IsQueuedForPeer() bool { return d.state == DeliveryStateQueuedForPeer }

// IsPending reports whether the status is Pending.
func (d DeliveryStatus) IsPending() bool { return d.state == DeliveryStatePending }

// IsDelivered reports whether the status is Delivered.
func (d DeliveryStatus) IsDelivered() bool { return d.state == DeliveryStateDelivered }

// IsRevoked reports whether the status is Revoked.
func (d DeliveryStatus) IsRevoked() bool { return d.state == DeliveryStateRevoked }

// DeliveredAt returns a copy of the delivery timestamp or nil.
func (d DeliveryStatus) DeliveredAt() *TimestampMs {
	if d.deliveredAt == nil {
		return nil
	}
	ts := *d.deliveredAt
	return &ts
}

// RevokedAt returns a copy of the revocation timestamp or nil.
func (d DeliveryStatus) RevokedAt() *TimestampMs {
	if d.revokedAt == nil {
		return nil
	}
	ts := *d.revokedAt
	return &ts
}

// Deliver transitions Pending -> Delivered{at}.
func (d DeliveryStatus) Deliver(at TimestampMs) (DeliveryStatus, bool) {
	if d.state != DeliveryStatePending {
		return DeliveryStatus{}, false
	}
	return DeliveredStatus(at), true
}

// Revoke transitions QueuedForPeer|Pending -> Revoked{at}.
func (d DeliveryStatus) Revoke(at TimestampMs) (DeliveryStatus, bool) {
	if d.state != DeliveryStateQueuedForPeer && d.state != DeliveryStatePending {
		return DeliveryStatus{}, false
	}
	return RevokedStatus(at), true
}

// RequeueExpired transitions Delivered -> Pending.
func (d DeliveryStatus) RequeueExpired() (DeliveryStatus, bool) {
	if d.state != DeliveryStateDelivered {
		return DeliveryStatus{}, false
	}
	return PendingStatus(), true
}

// ConfirmPeerIngest transitions QueuedForPeer -> Pending.
func (d DeliveryStatus) ConfirmPeerIngest() (DeliveryStatus, bool) {
	if d.state != DeliveryStateQueuedForPeer {
		return DeliveryStatus{}, false
	}
	return PendingStatus(), true
}

// AckState represents the persisted recipient acknowledgment lifecycle.
type AckState string

const (
	AckStateUnacked  AckState = "unacked"
	AckStateAccepted AckState = "accepted"
	AckStateStarted  AckState = "started"
	AckStateFinished AckState = "finished"
	AckStateFailed   AckState = "failed"
)

// ParseAckState parses a canonical ack state string.
func ParseAckState(raw string) (AckState, error) {
	switch AckState(raw) {
	case AckStateUnacked, AckStateAccepted, AckStateStarted, AckStateFinished, AckStateFailed:
		return AckState(raw), nil
	default:
		return "", newDomainError(ErrCodeInvalidAckState, "invalid ack_state: %q", raw)
	}
}

// IsTerminal reports whether the ack state is finished or failed.
func (a AckState) IsTerminal() bool {
	return a == AckStateFinished || a == AckStateFailed
}

// IsRequeueableOnTimeout reports whether an expired lease may be auto-requeued (unacked or accepted; never started/finished/failed).
func (a AckState) IsRequeueableOnTimeout() bool {
	return a == AckStateUnacked || a == AckStateAccepted
}

// AckStatus represents a recipient-settable acknowledgment progress transition target.
type AckStatus string

const (
	AckStatusAccepted AckStatus = "accepted"
	AckStatusStarted  AckStatus = "started"
	AckStatusFinished AckStatus = "finished"
	AckStatusFailed   AckStatus = "failed"
)

// ParseAckStatus parses a recipient-settable ack status string.
func ParseAckStatus(raw string) (AckStatus, error) {
	switch AckStatus(raw) {
	case AckStatusAccepted, AckStatusStarted, AckStatusFinished, AckStatusFailed:
		return AckStatus(raw), nil
	default:
		return "", newDomainError(
			ErrCodeInvalidAckStatus,
			"invalid ack status: %q (expected accepted, started, finished, or failed)",
			raw,
		)
	}
}

// IntoAckState converts an AckStatus into its corresponding AckState.
func (s AckStatus) IntoAckState() AckState {
	return AckState(s)
}

// ValidateAckNote trims an optional ack note, collapsing blank to nil and enforcing MaxAckNoteBytes.
func ValidateAckNote(raw *string) (*string, error) {
	if raw == nil {
		return nil, nil
	}
	trimmed := strings.TrimSpace(*raw)
	if trimmed == "" {
		return nil, nil
	}
	if len(trimmed) > MaxAckNoteBytes {
		return nil, newDomainError(
			ErrCodeInvalidAckNote,
			"invalid ack_note: ack_note exceeds %d UTF-8 bytes (got %d bytes)",
			MaxAckNoteBytes,
			len(trimmed),
		)
	}
	return &trimmed, nil
}

// ValidateAckTransition validates a recipient ack transition against delivery and current ack state.
func ValidateAckTransition(deliveryState DeliveryState, current AckState, requested AckStatus, messageID MessageId) (AckState, error) {
	if deliveryState == DeliveryStateQueuedForPeer || deliveryState == DeliveryStateRevoked {
		return "", &DomainError{
			Code:      ErrCodeInvalidAckTransition,
			MessageID: messageID,
			Message: fmt.Sprintf(
				"message %s cannot be acknowledged as %q because its delivery state is %q",
				messageID,
				requested,
				deliveryState,
			),
		}
	}

	allowed := false
	switch current {
	case AckStateUnacked, AckStateAccepted:
		allowed = requested == AckStatusAccepted ||
			requested == AckStatusStarted ||
			requested == AckStatusFinished ||
			requested == AckStatusFailed
	case AckStateStarted:
		allowed = requested == AckStatusStarted ||
			requested == AckStatusFinished ||
			requested == AckStatusFailed
	case AckStateFinished, AckStateFailed:
		allowed = false
	}

	if !allowed {
		return "", &DomainError{
			Code:      ErrCodeInvalidAckTransition,
			MessageID: messageID,
			Message: fmt.Sprintf(
				"message %s cannot transition ack_state from %q to %q",
				messageID,
				current,
				requested,
			),
		}
	}
	return requested.IntoAckState(), nil
}

// ValidateAckTimeoutSeconds validates an optional ack timeout (>= 1 and <= MaxAckTimeoutSeconds).
func ValidateAckTimeoutSeconds(timeout *uint64) (*uint64, error) {
	if timeout == nil {
		return nil, nil
	}
	if *timeout == 0 {
		return nil, newDomainError(ErrCodeInvalidAckTimeout, "invalid ack_timeout_seconds: ack_timeout_seconds must be >= 1")
	}
	if *timeout > MaxAckTimeoutSeconds {
		return nil, newDomainError(ErrCodeInvalidAckTimeout, "invalid ack_timeout_seconds: ack_timeout_seconds must be <= %d", MaxAckTimeoutSeconds)
	}
	val := *timeout
	return &val, nil
}

// ValidateSendAckLease validates storage-layer (requireAck, ackTimeoutSeconds) invariants.
func ValidateSendAckLease(requireAck bool, ackTimeoutSeconds *uint64) (*uint64, error) {
	validated, err := ValidateAckTimeoutSeconds(ackTimeoutSeconds)
	if err != nil {
		return nil, err
	}
	if requireAck {
		if validated == nil {
			return nil, newDomainError(ErrCodeInvalidAckTimeout, "invalid ack_timeout_seconds: `ack_timeout_seconds` is required when `require_ack` is true")
		}
		return validated, nil
	}
	if validated != nil {
		return nil, newDomainError(ErrCodeInvalidAckTimeout, "invalid ack_timeout_seconds: `ack_timeout_seconds` requires `require_ack: true`")
	}
	return nil, nil
}

// ResolveAckLease resolves wire (requireAck, ackTimeoutSeconds) against the configured default.
func ResolveAckLease(requireAck bool, ackTimeoutSeconds *uint64, defaultAckTimeoutSeconds uint64) (bool, *uint64, error) {
	validated, err := ValidateAckTimeoutSeconds(ackTimeoutSeconds)
	if err != nil {
		return false, nil, err
	}
	if !requireAck {
		if validated != nil {
			return false, nil, newDomainError(ErrCodeInvalidAckTimeout, "invalid ack_timeout_seconds: `ack_timeout_seconds` requires `require_ack: true`")
		}
		return false, nil, nil
	}
	effective := defaultAckTimeoutSeconds
	if validated != nil {
		effective = *validated
	}
	out, err := ValidateAckTimeoutSeconds(&effective)
	if err != nil {
		return false, nil, err
	}
	return true, out, nil
}

// ComputeAckDeadline computes deliveredAt + ackTimeoutSeconds*1000 when requireAck is true.
func ComputeAckDeadline(requireAck bool, ackTimeoutSeconds *uint64, deliveredAt TimestampMs) *TimestampMs {
	if !requireAck || ackTimeoutSeconds == nil {
		return nil
	}
	deadline := deliveredAt.SaturatingAddSecs(*ackTimeoutSeconds)
	return &deadline
}

// NextAckDeadlineOnAck computes the updated ack_deadline_at_ms on delivery or ack transition.
func NextAckDeadlineOnAck(deliveryState DeliveryState, requireAck bool, ackTimeoutSeconds *uint64, nextAckState AckState, now TimestampMs) *TimestampMs {
	if deliveryState != DeliveryStateDelivered || nextAckState.IsTerminal() {
		return nil
	}
	return ComputeAckDeadline(requireAck, ackTimeoutSeconds, now)
}

// IsAckLeaseExpired reports whether a delivered require_ack message is in a non-terminal ack state
// at or past its deadline at now.
func IsAckLeaseExpired(deliveryState DeliveryState, requireAck bool, ackState AckState, ackDeadlineAtMs *TimestampMs, now TimestampMs) bool {
	if deliveryState != DeliveryStateDelivered || !requireAck || ackState.IsTerminal() || ackDeadlineAtMs == nil {
		return false
	}
	return now.Int64() >= ackDeadlineAtMs.Int64()
}

// RedeliveryPolicy controls optional pre-drain re-queueing of expired unacked require_ack messages.
type RedeliveryPolicy struct {
	RedeliverOnAckTimeout bool
	MaxDeliveryAttempts   uint32
}

// DisabledRedeliveryPolicy returns a RedeliveryPolicy that never auto-requeues expired messages.
func DisabledRedeliveryPolicy() RedeliveryPolicy {
	return RedeliveryPolicy{RedeliverOnAckTimeout: false, MaxDeliveryAttempts: 0}
}

// EnabledRedeliveryPolicy enables bounded redelivery up to maxDeliveryAttempts total attempts.
func EnabledRedeliveryPolicy(maxDeliveryAttempts uint32) RedeliveryPolicy {
	return RedeliveryPolicy{
		RedeliverOnAckTimeout: true,
		MaxDeliveryAttempts:   maxDeliveryAttempts,
	}
}

// ShouldRequeue reports whether msg is an expired pre-start require_ack delivered message still
// below MaxDeliveryAttempts at now.
func (p RedeliveryPolicy) ShouldRequeue(msg MessageRecord, now TimestampMs) bool {
	return p.RedeliverOnAckTimeout &&
		msg.Status.IsDelivered() &&
		msg.AckState.IsRequeueableOnTimeout() &&
		msg.IsAckExpired(now) &&
		msg.DeliveryAttempts < p.MaxDeliveryAttempts
}
