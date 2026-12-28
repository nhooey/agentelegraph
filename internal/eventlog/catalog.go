// Package eventlog defines the downstream-agnostic CloudEvents 1.0 envelope,
// versioned 19-event schema catalog, body-redaction projection, and dispatcher
// interfaces for agentelegraph's append-only domain event log.
package eventlog

import (
	"fmt"
	"strings"
)

const (
	// SpecVersion is the CloudEvents specification version emitted on every envelope.
	SpecVersion = "1.0"

	// DataContentTypeJSON is the CloudEvents datacontenttype for JSON payloads.
	DataContentTypeJSON = "application/json"

	// TypePrefix prefixes every CloudEvents type attribute emitted by agentelegraph.
	TypePrefix = "io.github.nhooey.agentelegraph."

	// SourcePrefix prefixes every CloudEvents source URN.
	SourcePrefix = "urn:agentelegraph:node:"

	// DefaultNodeID is used in the source URN when node.id is unset.
	DefaultNodeID = "local"

	// DataSchemaBaseURI is the canonical URI prefix for pinned v1 event payload schemas.
	DataSchemaBaseURI = "https://github.com/nhooey/agentelegraph/schemas/events/v1/"

	// SchemaDir is the embedded directory path containing v1 Draft 2020-12 event schemas.
	SchemaDir = "schemas/events/v1"
)

// EventType identifies one of the 19 authoritative broker state transitions.
type EventType string

const (
	// Session transitions (4).
	TypeSessionRegistered EventType = "session.registered.v1"
	TypeSessionSuperseded EventType = "session.superseded.v1"
	TypeSessionExited     EventType = "session.exited.v1"
	TypeSessionPruned     EventType = "session.pruned.v1"

	// Message transitions (4).
	TypeMessageSent        EventType = "message.sent.v1"
	TypeMessageDelivered   EventType = "message.delivered.v1"
	TypeMessageRedelivered EventType = "message.redelivered.v1"
	TypeMessageRevoked     EventType = "message.revoked.v1"

	// Ack transition (1).
	TypeAckUpdated EventType = "ack.updated.v1"

	// Alert transitions (2).
	TypeAlertUnreadTimeout EventType = "alert.unread_timeout.v1"
	TypeAlertAckExpiry     EventType = "alert.ack_expiry.v1"

	// Awareness transitions (2).
	TypeAwarenessOutboundSurfaced EventType = "awareness.outbound_surfaced.v1"
	TypeAwarenessOutboundResolved EventType = "awareness.outbound_resolved.v1"

	// Policy transition (1).
	TypePolicyDenied EventType = "policy.denied.v1"

	// Federation transitions (5).
	TypeFederationEnqueued     EventType = "federation.enqueued.v1"
	TypeFederationRelayed      EventType = "federation.relayed.v1"
	TypeFederationIngested     EventType = "federation.ingested.v1"
	TypeFederationDeadLettered EventType = "federation.dead_lettered.v1"
	TypeFederationPeerRejected EventType = "federation.peer_rejected.v1"
)

// EventSpec describes the canonical metadata for a single versioned event type.
type EventSpec struct {
	ShortName       EventType
	Category        string
	Action          string
	Version         string
	CloudEventsType string
	SchemaFile      string
	DataSchemaURI   string
	CarriesBody     bool
}

var eventCatalog = []EventSpec{
	makeSpec(TypeSessionRegistered, false),
	makeSpec(TypeSessionSuperseded, false),
	makeSpec(TypeSessionExited, false),
	makeSpec(TypeSessionPruned, false),
	makeSpec(TypeMessageSent, true),
	makeSpec(TypeMessageDelivered, false),
	makeSpec(TypeMessageRedelivered, false),
	makeSpec(TypeMessageRevoked, false),
	makeSpec(TypeAckUpdated, false),
	makeSpec(TypeAlertUnreadTimeout, false),
	makeSpec(TypeAlertAckExpiry, false),
	makeSpec(TypeAwarenessOutboundSurfaced, false),
	makeSpec(TypeAwarenessOutboundResolved, false),
	makeSpec(TypePolicyDenied, false),
	makeSpec(TypeFederationEnqueued, true),
	makeSpec(TypeFederationRelayed, true),
	makeSpec(TypeFederationIngested, true),
	makeSpec(TypeFederationDeadLettered, true),
	makeSpec(TypeFederationPeerRejected, false),
}

var (
	catalogByShortName = make(map[EventType]EventSpec, len(eventCatalog))
	catalogByCEType    = make(map[string]EventSpec, len(eventCatalog))
)

func init() {
	for _, spec := range eventCatalog {
		catalogByShortName[spec.ShortName] = spec
		catalogByCEType[spec.CloudEventsType] = spec
	}
}

func makeSpec(shortName EventType, carriesBody bool) EventSpec {
	parts := strings.Split(string(shortName), ".")
	if len(parts) != 3 {
		panic(fmt.Sprintf("eventlog: invalid event type %q (expected <category>.<action>.<version>)", shortName))
	}
	schemaFile := string(shortName) + ".schema.json"
	return EventSpec{
		ShortName:       shortName,
		Category:        parts[0],
		Action:          parts[1],
		Version:         parts[2],
		CloudEventsType: TypePrefix + string(shortName),
		SchemaFile:      schemaFile,
		DataSchemaURI:   DataSchemaBaseURI + schemaFile,
		CarriesBody:     carriesBody,
	}
}

// AllEventSpecs returns an immutable copy of all 19 registered EventSpecs in canonical order.
func AllEventSpecs() []EventSpec {
	out := make([]EventSpec, len(eventCatalog))
	copy(out, eventCatalog)
	return out
}

// LookupSpec looks up an EventSpec by its short name (e.g. "message.sent.v1").
func LookupSpec(t EventType) (EventSpec, bool) {
	spec, ok := catalogByShortName[t]
	return spec, ok
}

// LookupSpecByCloudEventsType looks up an EventSpec by its full CloudEvents type
// (e.g. "io.github.nhooey.agentelegraph.message.sent.v1").
func LookupSpecByCloudEventsType(ceType string) (EventSpec, bool) {
	spec, ok := catalogByCEType[ceType]
	return spec, ok
}

// EffectiveNodeID returns the trimmed node ID or DefaultNodeID ("local") when empty.
func EffectiveNodeID(nodeID string) string {
	trimmed := strings.TrimSpace(nodeID)
	if trimmed == "" {
		return DefaultNodeID
	}
	return trimmed
}

// SourceURI builds the canonical CloudEvents source URN: urn:agentelegraph:node:<node_id|local>.
func SourceURI(nodeID string) string {
	return SourcePrefix + EffectiveNodeID(nodeID)
}

// NATSSubject builds the local JetStream subject `ag.events.<node>.<category>.<action>.<version>`
// for the given node ID and event type.
func NATSSubject(nodeID string, t EventType) (string, error) {
	spec, ok := LookupSpec(t)
	if !ok {
		return "", fmt.Errorf("unknown event type %q", t)
	}
	return fmt.Sprintf("ag.events.%s.%s.%s.%s", EffectiveNodeID(nodeID), spec.Category, spec.Action, spec.Version), nil
}
