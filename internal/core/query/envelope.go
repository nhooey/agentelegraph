package query

import (
	"encoding/json"
	"fmt"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
)

// PendingOutboundSummary is a compact summary of one still-pending or queued_for_peer outbound message.
type PendingOutboundSummary struct {
	MessageID            core.MessageId        `json:"message_id"`
	ToSession            core.SessionId        `json:"to_session"`
	ThreadID             *string               `json:"thread_id,omitempty"`
	DeliveryState        core.DeliveryState    `json:"delivery_state,omitempty"`
	AgeSeconds           uint64                `json:"age_seconds"`
	RecipientStatus      *core.RecipientStatus `json:"recipient_status,omitempty"`
	UnreadAlertInSeconds *uint64               `json:"unread_alert_in_seconds,omitempty"`
}

// MarshalJSON omits delivery_state when it is the default "pending" state, matching Rust wire JSON.
func (p PendingOutboundSummary) MarshalJSON() ([]byte, error) {
	type wire struct {
		MessageID            core.MessageId        `json:"message_id"`
		ToSession            core.SessionId        `json:"to_session"`
		ThreadID             *string               `json:"thread_id,omitempty"`
		DeliveryState        core.DeliveryState    `json:"delivery_state,omitempty"`
		AgeSeconds           uint64                `json:"age_seconds"`
		RecipientStatus      *core.RecipientStatus `json:"recipient_status,omitempty"`
		UnreadAlertInSeconds *uint64               `json:"unread_alert_in_seconds,omitempty"`
	}
	w := wire(p)
	if w.DeliveryState == core.DeliveryStatePending {
		w.DeliveryState = ""
	}
	return json.Marshal(w)
}

// UnmarshalJSON defaults omitted delivery_state to "pending".
func (p *PendingOutboundSummary) UnmarshalJSON(data []byte) error {
	type wire struct {
		MessageID            core.MessageId        `json:"message_id"`
		ToSession            core.SessionId        `json:"to_session"`
		ThreadID             *string               `json:"thread_id,omitempty"`
		DeliveryState        core.DeliveryState    `json:"delivery_state,omitempty"`
		AgeSeconds           uint64                `json:"age_seconds"`
		RecipientStatus      *core.RecipientStatus `json:"recipient_status,omitempty"`
		UnreadAlertInSeconds *uint64               `json:"unread_alert_in_seconds,omitempty"`
	}
	var w wire
	if err := json.Unmarshal(data, &w); err != nil {
		return err
	}
	if w.DeliveryState == "" {
		w.DeliveryState = core.DeliveryStatePending
	}
	*p = PendingOutboundSummary(w)
	return nil
}

// ResolvedOutboundState is the terminal resolution state for a previously surfaced unread outbound message.
type ResolvedOutboundState string

const (
	ResolvedOutboundDelivered ResolvedOutboundState = "delivered"
	ResolvedOutboundRevoked   ResolvedOutboundState = "revoked"
)

// ResolvedOutboundSummary is a one-time summary of a previously surfaced unread outbound message
// that has since been delivered or revoked.
type ResolvedOutboundSummary struct {
	MessageID     core.MessageId        `json:"message_id"`
	ToSession     core.SessionId        `json:"to_session"`
	ThreadID      *string               `json:"thread_id,omitempty"`
	State         ResolvedOutboundState `json:"state"`
	WaitedSeconds *uint64               `json:"waited_seconds,omitempty"`
}

// CallerAwareness is a piggybacked synchronous snapshot of a caller's still-pending outbound
// messages, waiting inbound queue count, and one-time resolved outbound summaries.
type CallerAwareness struct {
	PendingOutbound          []PendingOutboundSummary  `json:"pending_outbound"`
	PendingOutboundTotal     int                       `json:"pending_outbound_total"`
	PendingOutboundAgedTotal *int                      `json:"pending_outbound_aged_total,omitempty"`
	PendingInboundCount      int                       `json:"pending_inbound_count"`
	ResolvedOutbound         []ResolvedOutboundSummary `json:"resolved_outbound,omitempty"`
}

// IsEmpty reports whether PendingOutboundTotal, PendingInboundCount, and ResolvedOutbound are all zero/empty.
func (a CallerAwareness) IsEmpty() bool {
	return a.PendingOutboundTotal == 0 && a.PendingInboundCount == 0 && len(a.ResolvedOutbound) == 0
}

// ProjectCallerAwareness turns storage-level RawCallerAwareness and claimed one-time
// ResolvedOutboundSummary items into CallerAwareness with live in-process listener upgrades.
func ProjectCallerAwareness(
	raw RawCallerAwareness,
	pendingOutboundAgedTotal *int,
	resolvedOutbound []ResolvedOutboundSummary,
	now core.TimestampMs,
	activeListeners map[core.SessionId]struct{},
	includeOutbound bool,
	includeInbound bool,
) *CallerAwareness {
	var pendingOutbound []PendingOutboundSummary
	var pendingOutboundTotal int
	var agedTotal *int

	if includeOutbound {
		pendingOutbound = make([]PendingOutboundSummary, 0, len(raw.PendingOutbound))
		for _, item := range raw.PendingOutbound {
			status := cloneRecipientStatusPtr(item.RecipientStatus)
			if status != nil {
				if _, active := activeListeners[item.ToSession]; active {
					listening := core.RecipientStatusListening
					status = &listening
				}
			}
			pendingOutbound = append(pendingOutbound, PendingOutboundSummary{
				MessageID:            item.MessageID,
				ToSession:            item.ToSession,
				ThreadID:             cloneStringPtr(item.ThreadID),
				DeliveryState:        item.DeliveryState,
				AgeSeconds:           item.AgeSeconds,
				RecipientStatus:      status,
				UnreadAlertInSeconds: alerts.ComputeUnreadAlertInSeconds(item.UnreadAlertAt, item.UnreadAlertSent, now),
			})
		}
		pendingOutboundTotal = raw.PendingOutboundTotal
		if pendingOutboundAgedTotal != nil {
			v := *pendingOutboundAgedTotal
			agedTotal = &v
		}
	} else {
		pendingOutbound = []PendingOutboundSummary{}
	}

	pendingInboundCount := 0
	if includeInbound {
		pendingInboundCount = raw.PendingInboundCount
	}

	awareness := CallerAwareness{
		PendingOutbound:          pendingOutbound,
		PendingOutboundTotal:     pendingOutboundTotal,
		PendingOutboundAgedTotal: agedTotal,
		PendingInboundCount:      pendingInboundCount,
		ResolvedOutbound:         resolvedOutbound,
	}
	if awareness.IsEmpty() {
		return nil
	}
	return &awareness
}

// CommandEnvelope flattens a command payload alongside optional piggybacked CallerAwareness.
type CommandEnvelope[T any] struct {
	Data            T
	CallerAwareness *CallerAwareness
}

// NewCommandEnvelope wraps data with no piggybacked caller awareness.
func NewCommandEnvelope[T any](data T) CommandEnvelope[T] {
	return CommandEnvelope[T]{Data: data}
}

// NewCommandEnvelopeWithAwareness wraps data with optional awareness, collapsing empty
// awareness (IsEmpty()) to nil so wire payloads carry zero noise.
func NewCommandEnvelopeWithAwareness[T any](data T, awareness *CallerAwareness) CommandEnvelope[T] {
	if awareness == nil || awareness.IsEmpty() {
		return CommandEnvelope[T]{Data: data}
	}
	cp := *awareness
	return CommandEnvelope[T]{Data: data, CallerAwareness: &cp}
}

// MarshalJSON flattens Data's JSON object fields alongside optional "caller_awareness".
func (e CommandEnvelope[T]) MarshalJSON() ([]byte, error) {
	dataBytes, err := json.Marshal(e.Data)
	if err != nil {
		return nil, err
	}
	var obj map[string]json.RawMessage
	if err := json.Unmarshal(dataBytes, &obj); err != nil {
		return nil, fmt.Errorf("CommandEnvelope.Data must marshal to a JSON object: %w", err)
	}
	if obj == nil {
		obj = map[string]json.RawMessage{}
	}
	if e.CallerAwareness != nil && !e.CallerAwareness.IsEmpty() {
		awBytes, err := json.Marshal(e.CallerAwareness)
		if err != nil {
			return nil, err
		}
		obj["caller_awareness"] = awBytes
	}
	return json.Marshal(obj)
}

// UnmarshalJSON decodes a flattened CommandEnvelope JSON object into Data and CallerAwareness.
func (e *CommandEnvelope[T]) UnmarshalJSON(data []byte) error {
	var obj map[string]json.RawMessage
	if err := json.Unmarshal(data, &obj); err != nil {
		return err
	}
	var awareness *CallerAwareness
	if rawAw, ok := obj["caller_awareness"]; ok && string(rawAw) != "null" {
		var parsed CallerAwareness
		if err := json.Unmarshal(rawAw, &parsed); err != nil {
			return err
		}
		if !parsed.IsEmpty() {
			awareness = &parsed
		}
		delete(obj, "caller_awareness")
	}
	stripped, err := json.Marshal(obj)
	if err != nil {
		return err
	}
	var payload T
	if err := json.Unmarshal(stripped, &payload); err != nil {
		return err
	}
	e.Data = payload
	e.CallerAwareness = awareness
	return nil
}
