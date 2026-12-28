package core

// DomainEventKind identifies the authoritative broker state transition represented by a DomainEvent.
type DomainEventKind string

const (
	EventSessionRegistered DomainEventKind = "session.registered"
	EventSessionRefreshed  DomainEventKind = "session.refreshed"
	EventSessionTakenOver  DomainEventKind = "session.taken_over"
	EventSessionReclaimed  DomainEventKind = "session.reclaimed"
	EventSessionExited     DomainEventKind = "session.exited"
	EventMessageSent       DomainEventKind = "message.sent"
	EventMessageDelivered  DomainEventKind = "message.delivered"
	EventMessageRequeued   DomainEventKind = "message.requeued"
	EventMessageRevoked    DomainEventKind = "message.revoked"
	EventAckUpdated        DomainEventKind = "ack.updated"
)

// DomainEvent is a secret-free pure domain event emitted by BrokerState transitions
// for downstream serialization by the append-only CloudEvents event log (Domain 05).
//
// By construction, DomainEvent carries zero SessionSecret or credential fields.
type DomainEvent struct {
	Kind            DomainEventKind
	Timestamp       TimestampMs
	SessionID       SessionId
	FromSession     SessionId
	ToSession       SessionId
	MessageID       *MessageId
	ThreadID        *string
	SessionEpoch    uint64
	Vendor          string
	Workspace       string
	Mode            RegisterMode
	DeliveryState   DeliveryState
	AckState        AckState
	AckNote         *string
	DeliveryAttempt uint32
	Deduplicated    bool
}
