// Package alerts implements pure _broker synthetic alert metadata, forgery guards,
// sweep eligibility decisions, and notification builders.
package alerts

import (
	"fmt"
	"maps"
	"strconv"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
)

const (
	// AlertMetaKindKey tags broker-originated synthetic notification records.
	AlertMetaKindKey = "agentelegraph.kind"

	// AlertKindUnreadTimeout identifies a synthetic unread-timeout alert.
	AlertKindUnreadTimeout = "unread_timeout_alert"

	// AlertKindAckTimeout identifies a synthetic ack-timeout alert emitted when a started message's lease expires.
	AlertKindAckTimeout = "ack_timeout_alert"

	// AlertMetaOriginalMessageIDKey records the original pending message ID that triggered an alert.
	AlertMetaOriginalMessageIDKey = "agentelegraph.original_message_id"

	// AlertMetaOriginalToSessionKey records the original recipient session ID whose message triggered an alert.
	AlertMetaOriginalToSessionKey = "agentelegraph.original_to_session"

	// AlertMetaDeliveryStateKey records the original message's DeliveryState when an unread alert fired.
	AlertMetaDeliveryStateKey = "agentelegraph.delivery_state"

	// AlertMetaRecipientStatusKey records the original recipient's live RecipientStatus when an alert fired.
	AlertMetaRecipientStatusKey = "agentelegraph.recipient_status"

	// AlertMetaWaitedSecondsKey records whole elapsed seconds when an alert fired.
	AlertMetaWaitedSecondsKey = "agentelegraph.waited_seconds"

	// AlertMetaAckStateKey records the original message's AckState when an ack-timeout alert fired.
	AlertMetaAckStateKey = "agentelegraph.ack_state"
)

// UnreadTimeoutAlertMeta holds structured metadata carried by broker-originated synthetic
// unread-timeout alert records.
type UnreadTimeoutAlertMeta struct {
	OriginalMessageID core.MessageId
	OriginalToSession core.SessionId
	DeliveryState     core.DeliveryState
	RecipientStatus   *core.RecipientStatus
	WaitedSeconds     uint64
}

// ToMetadata serializes UnreadTimeoutAlertMeta into canonical message metadata.
func (m UnreadTimeoutAlertMeta) ToMetadata() map[string]string {
	meta := map[string]string{
		AlertMetaKindKey:              AlertKindUnreadTimeout,
		AlertMetaOriginalMessageIDKey: m.OriginalMessageID.String(),
		AlertMetaOriginalToSessionKey: m.OriginalToSession.String(),
		AlertMetaWaitedSecondsKey:     strconv.FormatUint(m.WaitedSeconds, 10),
	}
	if m.RecipientStatus != nil {
		meta[AlertMetaRecipientStatusKey] = string(*m.RecipientStatus)
	}
	if m.DeliveryState != core.DeliveryStatePending || m.RecipientStatus == nil {
		meta[AlertMetaDeliveryStateKey] = string(m.DeliveryState)
	}
	return meta
}

// ParseUnreadTimeoutAlertMeta parses structured unread-timeout alert metadata from a metadata map.
func ParseUnreadTimeoutAlertMeta(metadata map[string]string) (UnreadTimeoutAlertMeta, bool) {
	if !IsUnreadTimeoutAlertMetadata(metadata) {
		return UnreadTimeoutAlertMeta{}, false
	}
	rawMsgID, ok := metadata[AlertMetaOriginalMessageIDKey]
	if !ok {
		return UnreadTimeoutAlertMeta{}, false
	}
	parsedID, err := strconv.ParseInt(rawMsgID, 10, 64)
	if err != nil {
		return UnreadTimeoutAlertMeta{}, false
	}
	origMsgID, err := core.NewMessageId(parsedID)
	if err != nil {
		return UnreadTimeoutAlertMeta{}, false
	}
	rawTo, ok := metadata[AlertMetaOriginalToSessionKey]
	if !ok {
		return UnreadTimeoutAlertMeta{}, false
	}
	origTo, err := core.ParseSessionId(rawTo)
	if err != nil {
		return UnreadTimeoutAlertMeta{}, false
	}

	var recipientStatus *core.RecipientStatus
	if rawStatus, hasStatus := metadata[AlertMetaRecipientStatusKey]; hasStatus {
		parsedStatus, statusErr := core.ParseRecipientStatus(rawStatus)
		if statusErr != nil {
			return UnreadTimeoutAlertMeta{}, false
		}
		recipientStatus = &parsedStatus
	}

	var parsedState *core.DeliveryState
	if rawState, hasState := metadata[AlertMetaDeliveryStateKey]; hasState {
		st, stateErr := core.ParseDeliveryState(rawState)
		if stateErr != nil {
			return UnreadTimeoutAlertMeta{}, false
		}
		parsedState = &st
	}

	if recipientStatus == nil && parsedState == nil {
		return UnreadTimeoutAlertMeta{}, false
	}
	deliveryState := core.DeliveryStatePending
	if parsedState != nil {
		deliveryState = *parsedState
	}

	rawWaited, ok := metadata[AlertMetaWaitedSecondsKey]
	if !ok {
		return UnreadTimeoutAlertMeta{}, false
	}
	waited, err := strconv.ParseUint(rawWaited, 10, 64)
	if err != nil {
		return UnreadTimeoutAlertMeta{}, false
	}

	return UnreadTimeoutAlertMeta{
		OriginalMessageID: origMsgID,
		OriginalToSession: origTo,
		DeliveryState:     deliveryState,
		RecipientStatus:   recipientStatus,
		WaitedSeconds:     waited,
	}, true
}

// AckTimeoutAlertMeta holds structured metadata carried by broker-originated synthetic
// ack-timeout alert records.
type AckTimeoutAlertMeta struct {
	OriginalMessageID core.MessageId
	OriginalToSession core.SessionId
	AckState          core.AckState
	RecipientStatus   *core.RecipientStatus
	WaitedSeconds     uint64
}

// ToMetadata serializes AckTimeoutAlertMeta into canonical message metadata.
func (m AckTimeoutAlertMeta) ToMetadata() map[string]string {
	meta := map[string]string{
		AlertMetaKindKey:              AlertKindAckTimeout,
		AlertMetaOriginalMessageIDKey: m.OriginalMessageID.String(),
		AlertMetaOriginalToSessionKey: m.OriginalToSession.String(),
		AlertMetaAckStateKey:          string(m.AckState),
		AlertMetaWaitedSecondsKey:     strconv.FormatUint(m.WaitedSeconds, 10),
	}
	if m.RecipientStatus != nil {
		meta[AlertMetaRecipientStatusKey] = string(*m.RecipientStatus)
	}
	return meta
}

// ParseAckTimeoutAlertMeta parses structured ack-timeout alert metadata from a metadata map.
func ParseAckTimeoutAlertMeta(metadata map[string]string) (AckTimeoutAlertMeta, bool) {
	if !IsAckTimeoutAlertMetadata(metadata) {
		return AckTimeoutAlertMeta{}, false
	}
	rawMsgID, ok := metadata[AlertMetaOriginalMessageIDKey]
	if !ok {
		return AckTimeoutAlertMeta{}, false
	}
	parsedID, err := strconv.ParseInt(rawMsgID, 10, 64)
	if err != nil {
		return AckTimeoutAlertMeta{}, false
	}
	origMsgID, err := core.NewMessageId(parsedID)
	if err != nil {
		return AckTimeoutAlertMeta{}, false
	}
	rawTo, ok := metadata[AlertMetaOriginalToSessionKey]
	if !ok {
		return AckTimeoutAlertMeta{}, false
	}
	origTo, err := core.ParseSessionId(rawTo)
	if err != nil {
		return AckTimeoutAlertMeta{}, false
	}
	rawAckState, ok := metadata[AlertMetaAckStateKey]
	if !ok {
		return AckTimeoutAlertMeta{}, false
	}
	ackState, err := core.ParseAckState(rawAckState)
	if err != nil {
		return AckTimeoutAlertMeta{}, false
	}

	var recipientStatus *core.RecipientStatus
	if rawStatus, hasStatus := metadata[AlertMetaRecipientStatusKey]; hasStatus {
		parsedStatus, statusErr := core.ParseRecipientStatus(rawStatus)
		if statusErr != nil {
			return AckTimeoutAlertMeta{}, false
		}
		recipientStatus = &parsedStatus
	}

	rawWaited, ok := metadata[AlertMetaWaitedSecondsKey]
	if !ok {
		return AckTimeoutAlertMeta{}, false
	}
	waited, err := strconv.ParseUint(rawWaited, 10, 64)
	if err != nil {
		return AckTimeoutAlertMeta{}, false
	}

	return AckTimeoutAlertMeta{
		OriginalMessageID: origMsgID,
		OriginalToSession: origTo,
		AckState:          ackState,
		RecipientStatus:   recipientStatus,
		WaitedSeconds:     waited,
	}, true
}

// IsUnreadTimeoutAlertMetadata reports whether metadata is tagged as a synthetic unread-timeout alert.
func IsUnreadTimeoutAlertMetadata(metadata map[string]string) bool {
	return metadata[AlertMetaKindKey] == AlertKindUnreadTimeout
}

// IsUnreadTimeoutAlert reports whether msg is a broker-originated synthetic unread-timeout alert.
func IsUnreadTimeoutAlert(msg core.MessageRecord) bool {
	return msg.FromSession.String() == core.BrokerSystemSessionID && IsUnreadTimeoutAlertMetadata(msg.Metadata)
}

// IsAckTimeoutAlertMetadata reports whether metadata is tagged as a synthetic ack-timeout alert.
func IsAckTimeoutAlertMetadata(metadata map[string]string) bool {
	return metadata[AlertMetaKindKey] == AlertKindAckTimeout
}

// IsAckTimeoutAlert reports whether msg is a broker-originated synthetic ack-timeout alert.
func IsAckTimeoutAlert(msg core.MessageRecord) bool {
	return msg.FromSession.String() == core.BrokerSystemSessionID && IsAckTimeoutAlertMetadata(msg.Metadata)
}

// IsBrokerAlertMetadata reports whether metadata is tagged as any broker-originated synthetic alert.
func IsBrokerAlertMetadata(metadata map[string]string) bool {
	return IsUnreadTimeoutAlertMetadata(metadata) || IsAckTimeoutAlertMetadata(metadata)
}

// IsBrokerAlert reports whether msg is a broker-originated synthetic alert.
func IsBrokerAlert(msg core.MessageRecord) bool {
	return msg.FromSession.String() == core.BrokerSystemSessionID && IsBrokerAlertMetadata(msg.Metadata)
}

// ValidateUserSubmission rejects non-system attempts to spoof the _broker sender or supply
// reserved agentelegraph.* / envelope metadata keys.
func ValidateUserSubmission(fromSession core.SessionId, metadata map[string]string) error {
	if fromSession.String() == core.BrokerSystemSessionID {
		return &core.DomainError{
			Code:        core.ErrCodeInvalidSessionID,
			FromSession: fromSession,
			Message:     fmt.Sprintf("invalid session_id: session ID %q is reserved for broker system notifications", core.BrokerSystemSessionID),
		}
	}
	return core.ValidateUserMessageMetadata(metadata)
}

// ValidateSystemAlert verifies that a broker alert record originates from _broker, carries valid
// alert metadata, and obeys anti-loop invariants (require_ack == false, unread_alert_at == nil).
func ValidateSystemAlert(msg core.MessageRecord) error {
	if msg.FromSession.String() != core.BrokerSystemSessionID {
		return &core.DomainError{
			Code:        core.ErrCodeInvalidSessionID,
			FromSession: msg.FromSession,
			Message:     fmt.Sprintf("forged broker alert sender %q: system alerts must originate from %q", msg.FromSession, core.BrokerSystemSessionID),
		}
	}
	if !IsBrokerAlertMetadata(msg.Metadata) {
		return &core.DomainError{
			Code:    core.ErrCodeInvalidMessageMetadata,
			Message: fmt.Sprintf("missing or unknown %q metadata on system alert", AlertMetaKindKey),
		}
	}
	if msg.RequireAck {
		return &core.DomainError{
			Code:    core.ErrCodeInvalidAckTimeout,
			Message: "synthetic broker alert must never require ack",
		}
	}
	if msg.UnreadAlertAt != nil {
		return &core.DomainError{
			Code:    core.ErrCodeInvalidTimestamp,
			Message: "synthetic broker alert must never schedule a follow-up unread alert",
		}
	}
	return nil
}

// ResolveUnreadAlertDeadline computes the unread alert deadline from per-message override and default.
//   - nil: falls back to defaultUnreadAlertAfterSeconds (0 disables alerts)
//   - 0: explicitly disables the unread timeout alert
//   - n > 0: schedules a single unread alert at now + n seconds
func ResolveUnreadAlertDeadline(notifyIfUnreadAfterSeconds *uint64, defaultUnreadAlertAfterSeconds uint64, now core.TimestampMs) *core.TimestampMs {
	effective := defaultUnreadAlertAfterSeconds
	if notifyIfUnreadAfterSeconds != nil {
		effective = *notifyIfUnreadAfterSeconds
	}
	if effective == 0 {
		return nil
	}
	deadline := now.SaturatingAddSecs(effective)
	return &deadline
}

// ComputeUnreadAlertInSeconds computes remaining whole seconds until an unsent unread-timeout
// alert deadline at now, rounding sub-second remainders up so 0 only surfaces at or past deadline.
func ComputeUnreadAlertInSeconds(unreadAlertAt, unreadAlertSentAt *core.TimestampMs, now core.TimestampMs) *uint64 {
	if unreadAlertSentAt != nil || unreadAlertAt == nil {
		return nil
	}
	remainingMs := core.ElapsedMsSince(*unreadAlertAt, now)
	secs := divCeilUint64(remainingMs, 1_000)
	return &secs
}

func divCeilUint64(n, d uint64) uint64 {
	if n == 0 {
		return 0
	}
	return (n-1)/d + 1
}

// AlertSweepKind identifies the kind of broker-generated timeout alert sweep.
type AlertSweepKind string

const (
	AlertSweepUnreadTimeout AlertSweepKind = "unread_timeout"
	AlertSweepAckExpiry     AlertSweepKind = "ack_expiry"
)

// Label returns the human-readable label used in structured logs.
func (k AlertSweepKind) Label() string {
	switch k {
	case AlertSweepUnreadTimeout:
		return "unread timeout"
	case AlertSweepAckExpiry:
		return "ack timeout"
	default:
		return string(k)
	}
}

// BuildInput constructs the synthetic broker notification input for a claimed due message.
func (k AlertSweepKind) BuildInput(original core.MessageRecord, recipientStatus *core.RecipientStatus, now core.TimestampMs) (core.SendMessageInput, error) {
	switch k {
	case AlertSweepUnreadTimeout:
		return BuildUnreadTimeoutAlertInput(original, recipientStatus, now)
	case AlertSweepAckExpiry:
		return BuildAckTimeoutAlertInput(original, recipientStatus, now)
	default:
		return core.SendMessageInput{}, &core.DomainError{
			Code:    core.ErrCodeInvalidMessageMetadata,
			Message: fmt.Sprintf("unknown alert sweep kind %q", k),
		}
	}
}

// AlertSuppressionReason explains why a claimed due alert was suppressed rather than enqueued.
type AlertSuppressionReason string

const (
	SuppressionSyntheticAlert     AlertSuppressionReason = "synthetic_alert"
	SuppressionSenderUnregistered AlertSuppressionReason = "sender_unregistered"
	SuppressionSenderSendOnly     AlertSuppressionReason = "sender_send_only"
	SuppressionSenderInactive     AlertSuppressionReason = "sender_inactive"
)

// AlertDecision is the pure eligibility decision for a claimed due broker alert.
type AlertDecision struct {
	Enqueue           bool
	SuppressionReason AlertSuppressionReason
}

// SuppressedAlert is an audit record for a claimed alert suppressed without enqueueing.
type SuppressedAlert struct {
	OriginalMessageID core.MessageId
	FromSession       core.SessionId
	ToSession         core.SessionId
	Reason            AlertSuppressionReason
}

// AlertSweepOutcome holds the result of an alert sweep transaction.
type AlertSweepOutcome struct {
	ClaimedCount int
	Enqueued     []core.MessageRecord
	Suppressed   []SuppressedAlert
}

// ClassifyLiveSessionStatus joins live in-process listener presence with persisted session state.
func ClassifyLiveSessionStatus(session *core.SessionRecord, hasActiveListener bool, now core.TimestampMs, ttlSeconds uint64) core.RecipientStatus {
	if hasActiveListener {
		return core.RecipientStatusListening
	}
	if session != nil && session.ExitedAt == nil {
		return core.ClassifyRecipientStatus(false, session.LastSeenAt, now, ttlSeconds)
	}
	return core.RecipientStatusStale
}

// ClassifyStoredRecipientStatus classifies storage-level liveness without live listener state.
func ClassifyStoredRecipientStatus(lastSeenAt, exitedAt *core.TimestampMs, now core.TimestampMs, sessionTTLSeconds uint64) core.RecipientStatus {
	if lastSeenAt != nil && exitedAt == nil {
		return core.ClassifyRecipientStatus(false, *lastSeenAt, now, sessionTTLSeconds)
	}
	return core.RecipientStatusStale
}

// DecideUnreadAlert evaluates anti-loop and sender-eligibility rules for a claimed due broker alert.
func DecideUnreadAlert(original core.MessageRecord, sender *core.SessionRecord, senderHasListener bool, now core.TimestampMs, ttlSeconds uint64) AlertDecision {
	if IsBrokerAlert(original) {
		return AlertDecision{Enqueue: false, SuppressionReason: SuppressionSyntheticAlert}
	}
	if sender == nil {
		return AlertDecision{Enqueue: false, SuppressionReason: SuppressionSenderUnregistered}
	}
	if sender.Mode == core.RegisterModeSendOnly {
		return AlertDecision{Enqueue: false, SuppressionReason: SuppressionSenderSendOnly}
	}
	senderStatus := ClassifyLiveSessionStatus(sender, senderHasListener, now, ttlSeconds)
	if senderStatus == core.RecipientStatusStale {
		return AlertDecision{Enqueue: false, SuppressionReason: SuppressionSenderInactive}
	}
	return AlertDecision{Enqueue: true}
}

// BuildUnreadTimeoutAlertInput builds the broker-originated synthetic unread-timeout notification
// addressed back to original.FromSession.
func BuildUnreadTimeoutAlertInput(original core.MessageRecord, recipientStatus *core.RecipientStatus, now core.TimestampMs) (core.SendMessageInput, error) {
	waitedMs := core.ElapsedMsSince(now, original.CreatedAt)
	waitedSeconds := waitedMs / 1_000
	deliveryState := original.Status.State()
	var effectiveStatus *core.RecipientStatus
	if deliveryState != core.DeliveryStateQueuedForPeer && recipientStatus != nil {
		st := *recipientStatus
		effectiveStatus = &st
	}

	meta := UnreadTimeoutAlertMeta{
		OriginalMessageID: original.ID,
		OriginalToSession: original.ToSession,
		DeliveryState:     deliveryState,
		RecipientStatus:   effectiveStatus,
		WaitedSeconds:     waitedSeconds,
	}

	waitedLabel := FormatHumantimeMs(waitedMs)
	remoteNode := parseRemoteNode(original.ToSession.String())

	var body string
	switch {
	case deliveryState == core.DeliveryStateQueuedForPeer:
		if remoteNode != nil {
			body = fmt.Sprintf(
				"Unread after %s: message #%s to %q is still queued_for_peer; peer %s unreachable or buffered.",
				waitedLabel, original.ID, original.ToSession, *remoteNode,
			)
		} else {
			body = fmt.Sprintf(
				"Unread after %s: message #%s to %q is still queued_for_peer; remote peer unreachable or buffered.",
				waitedLabel, original.ID, original.ToSession,
			)
		}
	case deliveryState == core.DeliveryStatePending && effectiveStatus != nil:
		body = fmt.Sprintf(
			"Unread after %s: message #%s to %q is still pending (recipient status: %s).",
			waitedLabel, original.ID, original.ToSession, *effectiveStatus,
		)
	case deliveryState == core.DeliveryStatePending && effectiveStatus == nil:
		if remoteNode != nil {
			body = fmt.Sprintf(
				"Unread after %s: message #%s to %q is still pending on peer %s.",
				waitedLabel, original.ID, original.ToSession, *remoteNode,
			)
		} else {
			body = fmt.Sprintf(
				"Unread after %s: message #%s to %q is still pending.",
				waitedLabel, original.ID, original.ToSession,
			)
		}
	default:
		body = fmt.Sprintf(
			"Unread after %s: message #%s to %q is still %s.",
			waitedLabel, original.ID, original.ToSession, deliveryState,
		)
	}

	brokerID, err := core.ParseSessionId(core.BrokerSystemSessionID)
	if err != nil {
		return core.SendMessageInput{}, err
	}

	return core.SendMessageInput{
		FromSession:       brokerID,
		ToSession:         original.FromSession,
		ThreadID:          cloneStringPtr(original.ThreadID),
		IdempotencyKey:    nil,
		Body:              body,
		Metadata:          cloneStringMap(meta.ToMetadata()),
		RequireAck:        false,
		AckTimeoutSeconds: nil,
		UnreadAlertAt:     nil,
		Now:               now,
	}, nil
}

// BuildAckTimeoutAlertInput builds the broker-originated synthetic ack-timeout notification
// addressed back to original.FromSession when a started message's lease expires.
func BuildAckTimeoutAlertInput(original core.MessageRecord, recipientStatus *core.RecipientStatus, now core.TimestampMs) (core.SendMessageInput, error) {
	since := original.CreatedAt
	if original.AckUpdatedAtMs != nil {
		since = *original.AckUpdatedAtMs
	} else if deliveredAt := original.Status.DeliveredAt(); deliveredAt != nil {
		since = *deliveredAt
	}
	waitedMs := core.ElapsedMsSince(now, since)
	waitedSeconds := waitedMs / 1_000

	var statusCopy *core.RecipientStatus
	if recipientStatus != nil {
		st := *recipientStatus
		statusCopy = &st
	}

	meta := AckTimeoutAlertMeta{
		OriginalMessageID: original.ID,
		OriginalToSession: original.ToSession,
		AckState:          original.AckState,
		RecipientStatus:   statusCopy,
		WaitedSeconds:     waitedSeconds,
	}

	waitedLabel := FormatHumantimeMs(waitedMs)
	remoteNode := parseRemoteNode(original.ToSession.String())

	var body string
	switch {
	case statusCopy != nil:
		body = fmt.Sprintf(
			"Ack lease expired after %s: message #%s to %q is still %s (recipient status: %s).",
			waitedLabel, original.ID, original.ToSession, original.AckState, *statusCopy,
		)
	case remoteNode != nil:
		body = fmt.Sprintf(
			"Ack lease expired after %s: message #%s to %q is still %s on peer %s.",
			waitedLabel, original.ID, original.ToSession, original.AckState, *remoteNode,
		)
	default:
		body = fmt.Sprintf(
			"Ack lease expired after %s: message #%s to %q is still %s.",
			waitedLabel, original.ID, original.ToSession, original.AckState,
		)
	}

	brokerID, err := core.ParseSessionId(core.BrokerSystemSessionID)
	if err != nil {
		return core.SendMessageInput{}, err
	}

	return core.SendMessageInput{
		FromSession:       brokerID,
		ToSession:         original.FromSession,
		ThreadID:          cloneStringPtr(original.ThreadID),
		IdempotencyKey:    nil,
		Body:              body,
		Metadata:          cloneStringMap(meta.ToMetadata()),
		RequireAck:        false,
		AckTimeoutSeconds: nil,
		UnreadAlertAt:     nil,
		Now:               now,
	}, nil
}

type durationUnit struct {
	seconds uint64
	suffix  string
}

var durationUnits = []durationUnit{
	{seconds: 86_400, suffix: "d"},
	{seconds: 3_600, suffix: "h"},
	{seconds: 60, suffix: "m"},
	{seconds: 1, suffix: "s"},
}

// FormatDurationSeconds formats whole seconds into compact humantime-compatible strings
// (e.g. "0s", "45s", "1m 30s", "5m", "1h").
func FormatDurationSeconds(seconds uint64) string {
	if seconds == 0 {
		return "0s"
	}
	rem := seconds
	parts := make([]string, 0, len(durationUnits))
	for _, u := range durationUnits {
		if rem >= u.seconds {
			count := rem / u.seconds
			rem %= u.seconds
			parts = append(parts, strconv.FormatUint(count, 10)+u.suffix)
		}
	}
	return strings.Join(parts, " ")
}

// FormatHumantimeMs formats a millisecond duration into a compact human-readable string:
//   - 0 -> "0ms"
//   - < 1s -> whole milliseconds ("420ms", "999ms")
//   - >= 1s -> rounded to whole seconds ("1s", "4s", "1m", "1m 12s", "1h 2m")
func FormatHumantimeMs(ms uint64) string {
	if ms == 0 {
		return "0ms"
	}
	if ms < 1_000 {
		return strconv.FormatUint(ms, 10) + "ms"
	}
	roundedSecs := ms / 1_000
	if ms%1_000 >= 500 {
		roundedSecs++
	}
	return FormatDurationSeconds(roundedSecs)
}

func parseRemoteNode(session string) *core.NodeId {
	addr, err := core.ParsePeerAddress(session)
	if err != nil {
		return nil
	}
	return addr.Node()
}

func cloneStringPtr(p *string) *string {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneStringMap(m map[string]string) map[string]string {
	if m == nil {
		return map[string]string{}
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
}
