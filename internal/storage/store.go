package storage

import (
	"fmt"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

const (
	// DefaultDetachedMcpSessionTTLSeconds is the default TTL after which detached mcp_sessions
	// rows are pruned.
	DefaultDetachedMcpSessionTTLSeconds uint64 = 3600

	// DefaultMaxDetachedMcpSessions is the default maximum number of detached mcp_sessions rows
	// retained before evicting the oldest.
	DefaultMaxDetachedMcpSessions = 1024
)

// StoredMcpSession holds persisted Streamable HTTP MCP transport session state used to
// transparently restore Mcp-Session-Id connections across broker restarts.
type StoredMcpSession struct {
	McpSessionID         string
	InitializeParamsJSON string
	BoundSessionID       *core.SessionId
	SessionEpoch         uint64
	UpdatedAtMs          core.TimestampMs
}

// StoredRegistration holds the result of BrokerStore.Register.
type StoredRegistration struct {
	Session            core.SessionRecord
	SessionSecret      core.SessionSecret
	Created            bool
	SupersededExisting bool
}

// StoredMessage holds the result of storing or deduplicating a message.
type StoredMessage struct {
	Message      core.MessageRecord
	Deduplicated bool
}

// AlertSweepContext holds parameters passed to BrokerStore.ClaimAndEnqueueDueAlerts.
type AlertSweepContext struct {
	Now               core.TimestampMs
	Limit             int
	SessionTTLSeconds uint64
	ActiveListeners   map[core.SessionId]struct{}
}

// RecordFederatedOutboundInput holds input for persisting an outbound federated message mirror
// in DeliveryStateQueuedForPeer keyed by (OriginNode, EnvelopeID).
type RecordFederatedOutboundInput struct {
	OriginNode        core.NodeId
	EnvelopeID        core.EnvelopeId
	FromSession       core.SessionId
	ToSession         core.SessionId
	ThreadID          *string
	IdempotencyKey    *core.IdempotencyKey
	Body              string
	Metadata          map[string]string
	RequireAck        bool
	AckTimeoutSeconds *uint64
	UnreadAlertAt     *core.TimestampMs
	Now               core.TimestampMs
}

// IngestFederatedMessageInput holds input for idempotently ingesting an inbound remote message
// keyed by (OriginNode, EnvelopeID).
type IngestFederatedMessageInput struct {
	OriginNode        core.NodeId
	OriginMessageID   *core.MessageId
	EnvelopeID        core.EnvelopeId
	FromSession       core.SessionId
	ToSession         core.SessionId
	ThreadID          *string
	Body              string
	Metadata          map[string]string
	RequireAck        bool
	AckTimeoutSeconds *uint64
	Now               core.TimestampMs
}

// FederatedStateResult classifies the outcome of a federated message state transition.
type FederatedStateResult string

const (
	FederatedStateApplied        FederatedStateResult = "applied"
	FederatedStateAlreadyApplied FederatedStateResult = "already_applied"
	FederatedStateNotFound       FederatedStateResult = "not_found"
)

// FederatedStateOutcome holds the result of a federated state transition.
type FederatedStateOutcome struct {
	Status           FederatedStateResult
	Message          *core.MessageRecord
	PreviousAckState core.AckState
}

// ApplyFederatedDeliveryReceiptInput holds input for applying a remote delivery receipt to a
// message keyed by (OriginNode, EnvelopeID). RemoteNode is the authenticated node that
// originated the delivery receipt and must match the mirrored message's remote recipient node.
type ApplyFederatedDeliveryReceiptInput struct {
	OriginNode  core.NodeId
	EnvelopeID  core.EnvelopeId
	RemoteNode  core.NodeId
	DeliveredAt core.TimestampMs
}

// ApplyFederatedAckInput holds input for idempotently and monotonically applying a remote ack
// update to a message keyed by (OriginNode, EnvelopeID). RemoteNode is the authenticated node
// that originated the ack and must match the mirrored message's remote recipient node.
type ApplyFederatedAckInput struct {
	OriginNode  core.NodeId
	EnvelopeID  core.EnvelopeId
	RemoteNode  core.NodeId
	AckStatus   core.AckStatus
	AckNote     *string
	UpdatedAt   core.TimestampMs
	DeliveredAt *core.TimestampMs
}

// ValidateFederatedRemoteNodeRequired verifies that remoteNode is non-empty before applying
// a remote delivery receipt or ack to a mirrored outbound message.
func ValidateFederatedRemoteNodeRequired(remoteNode core.NodeId) error {
	if remoteNode.IsZero() {
		return NewDomainError(&core.DomainError{
			Code:    core.ErrCodeUnauthorizedSession,
			Message: "federated state update requires a non-empty remote_node",
		})
	}
	return nil
}

// ValidateFederatedRemoteNode verifies that remoteNode is non-empty and matches the remote
// recipient node encoded in existing.ToSession (`<session>@<node>`).
func ValidateFederatedRemoteNode(existing core.MessageRecord, remoteNode core.NodeId) error {
	if err := ValidateFederatedRemoteNodeRequired(remoteNode); err != nil {
		return err
	}
	addr, err := core.ParsePeerAddress(existing.ToSession.String())
	if err != nil || addr.Node() == nil {
		return NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			MessageID: existing.ID,
			Message:   fmt.Sprintf("message %s recipient %q is not a host-qualified remote session", existing.ID, existing.ToSession),
		})
	}
	if *addr.Node() != remoteNode {
		return NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			MessageID: existing.ID,
			Message:   fmt.Sprintf("remote node %q is not authorized to update message %s addressed to %q", remoteNode, existing.ID, existing.ToSession),
		})
	}
	return nil
}

// ApplyFederatedRevokeInput holds input for idempotently applying a remote revoke transition
// to a message keyed by (OriginNode, EnvelopeID).
type ApplyFederatedRevokeInput struct {
	OriginNode core.NodeId
	EnvelopeID core.EnvelopeId
	RevokedAt  core.TimestampMs
}

// SessionWrite pairs a SessionRecord with its protected status for atomic delta persistence.
type SessionWrite struct {
	Record    core.SessionRecord
	Protected bool
}

// StateDelta captures the minimal, targeted mutations produced by a single BrokerStore
// operation. Planning a StateDelta reads current state without mutating it or cloning
// unaffected records; applying a StateDelta updates in-memory state in O(|delta|) time
// only after durable persistence (if any) succeeds.
type StateDelta struct {
	PutSessions       []SessionWrite
	DeleteSessions    []core.SessionId
	PutSecrets        map[core.SessionId]core.SessionSecret
	DeleteSecrets     []core.SessionId
	PutMessages       []core.MessageRecord
	DeleteMessages    []core.MessageRecord
	PutMcpSessions    []StoredMcpSession
	DeleteMcpSessions []string
	NextMessageID     *int64
}

// IsEmpty reports whether d carries zero state mutations.
func (d StateDelta) IsEmpty() bool {
	return len(d.PutSessions) == 0 &&
		len(d.DeleteSessions) == 0 &&
		len(d.PutSecrets) == 0 &&
		len(d.DeleteSecrets) == 0 &&
		len(d.PutMessages) == 0 &&
		len(d.DeleteMessages) == 0 &&
		len(d.PutMcpSessions) == 0 &&
		len(d.DeleteMcpSessions) == 0 &&
		d.NextMessageID == nil
}

// FederationLookupFunc resolves a persisted message by its (origin_node, envelope_id) pair.
type FederationLookupFunc func(originNode core.NodeId, envelopeID core.EnvelopeId) (core.MessageRecord, bool, error)

// StateEngineHooks configures optional persistence and index-lookup callbacks invoked
// by StateEngine while holding its exclusive write lock.
type StateEngineHooks struct {
	// CommitDelta persists delta atomically before StateEngine applies it in memory.
	// Returning a non-nil error leaves in-memory state unchanged.
	CommitDelta func(delta StateDelta) error

	// LookupFederation resolves (originNode, envelopeID) via a durable secondary index
	// (such as bbolt's bucketFederationIndex) while the engine write lock is held.
	LookupFederation FederationLookupFunc
}

// BrokerStore is the persistence effect boundary separating storage from pure domain logic
// and transport handlers.
type BrokerStore interface {
	HealthCheck() error

	ListSessions(now core.TimestampMs, ttlSeconds uint64) ([]core.PeerSummary, error)
	GetSession(sessionID core.SessionId) (*core.SessionRecord, error)
	VerifySessionSecret(sessionID core.SessionId, secret core.SessionSecret) (bool, error)
	Register(input core.RegisterInput) (StoredRegistration, error)
	MarkSessionExited(sessionID core.SessionId, exitedAt core.TimestampMs) (bool, error)

	ListMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error)
	GetMessage(callerSession core.SessionId, messageID core.MessageId) (core.MessageRecord, error)
	SendMessage(input core.SendMessageInput) (StoredMessage, error)
	SendMessagesBatch(inputs []core.SendMessageInput) ([]StoredMessage, error)
	DrainUnread(sessionID core.SessionId, now core.TimestampMs, redelivery core.RedeliveryPolicy) ([]core.MessageRecord, error)
	DrainMatchingReply(
		toSession, fromSession core.SessionId,
		threadID *string,
		since, now core.TimestampMs,
		redelivery core.RedeliveryPolicy,
	) (*core.MessageRecord, error)
	AckMessage(input core.AckMessageInput) (core.MessageRecord, error)
	RevokeMessage(fromSession core.SessionId, messageID core.MessageId, now core.TimestampMs) (core.MessageRecord, error)

	Query(q query.Query, ctx query.StorageQueryContext) (query.QueryResponse, error)
	CallerAwareness(req query.CallerAwarenessRequest) (query.RawCallerAwareness, error)
	MarkOutboundUnreadSurfaced(fromSession core.SessionId, messageIDs []core.MessageId, now core.TimestampMs) (int, error)
	ClaimResolvedOutboundUnreads(fromSession core.SessionId, now core.TimestampMs) ([]query.ResolvedOutboundSummary, error)

	ClaimAndEnqueueDueAlerts(kind alerts.AlertSweepKind, ctx AlertSweepContext) (alerts.AlertSweepOutcome, error)

	PruneExpired(now core.TimestampMs, ttlSeconds uint64) (int, error)

	LoadMcpSession(mcpSessionID string) (*StoredMcpSession, error)
	SaveMcpSession(session StoredMcpSession) error
	BindMcpSession(mcpSessionID string, boundSessionID core.SessionId, sessionEpoch uint64, updatedAtMs core.TimestampMs) error
	DeleteMcpSession(mcpSessionID string) error
	CountMcpSessionsForBinding(sessionID core.SessionId, sessionEpoch uint64) (int, error)
	PruneDetachedMcpSessions(now core.TimestampMs, ttlSeconds uint64, maxDetached int) (int, error)

	RecordFederatedOutbound(input RecordFederatedOutboundInput) (StoredMessage, error)
	PromoteFederatedOutboundToPending(originNode core.NodeId, envelopeID core.EnvelopeId) (FederatedStateOutcome, error)
	IngestFederatedMessage(input IngestFederatedMessageInput) (StoredMessage, error)
	ApplyFederatedDeliveryReceipt(input ApplyFederatedDeliveryReceiptInput) (FederatedStateOutcome, error)
	ApplyFederatedAck(input ApplyFederatedAckInput) (FederatedStateOutcome, error)
	ApplyFederatedRevoke(input ApplyFederatedRevokeInput) (FederatedStateOutcome, error)
}
