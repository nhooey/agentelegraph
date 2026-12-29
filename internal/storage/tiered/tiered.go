package tiered

import (
	"cmp"
	"errors"
	"fmt"
	"slices"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
)

// StateSnapshotter is implemented by active BrokerStore implementations (such as
// *bbolt.BboltStore and *storage.InMemoryStore) that expose a consistent cloned
// core.BrokerState snapshot for deduplicated read merging.
type StateSnapshotter interface {
	State() core.BrokerState
}

// Options configures a TieredStore composing an active BrokerStore with monthly
// archive partitions.
type Options struct {
	// Active is the mutable active store (typically *bbolt.BboltStore). Required.
	Active storage.BrokerStore

	// ArchiveDir is the directory containing YYYY-MM.ndjson.zst and YYYY-MM.meta.json
	// files. Ignored when Archive is explicitly provided.
	ArchiveDir string

	// Archive is an optional pre-configured ArchiveReader (for example with test hooks).
	// When nil, New constructs NewArchiveReader(ArchiveDir).
	Archive *ArchiveReader

	// IncludeInQueries is the default for storage.archive.include_in_queries when a
	// query does not explicitly specify include_archive.
	IncludeInQueries bool
}

// TieredStore implements storage.BrokerStore by composing an active store with a
// manifest-pruned ArchiveReader. Read-only operations transparently merge active and
// archived messages deduplicated by MessageId (active wins), while mutating operations
// enforce terminal archive immutability.
type TieredStore struct {
	active           storage.BrokerStore
	archive          *ArchiveReader
	includeInQueries bool
}

var _ storage.BrokerStore = (*TieredStore)(nil)

// New constructs a TieredStore from opts.
func New(opts Options) (*TieredStore, error) {
	if opts.Active == nil {
		return nil, errors.New("tiered store requires a non-nil Active BrokerStore")
	}
	reader := opts.Archive
	if reader == nil {
		reader = NewArchiveReader(opts.ArchiveDir)
	}
	return &TieredStore{
		active:           opts.Active,
		archive:          reader,
		includeInQueries: opts.IncludeInQueries,
	}, nil
}

// Active returns the underlying active BrokerStore.
func (s *TieredStore) Active() storage.BrokerStore {
	return s.active
}

// Archive returns the underlying manifest-pruned ArchiveReader.
func (s *TieredStore) Archive() *ArchiveReader {
	return s.archive
}

// IncludeInQueries reports the configured default include_in_queries setting.
func (s *TieredStore) IncludeInQueries() bool {
	return s.includeInQueries
}

func (s *TieredStore) HealthCheck() error {
	return s.active.HealthCheck()
}

func (s *TieredStore) ListSessions(now core.TimestampMs, ttlSeconds uint64) ([]core.PeerSummary, error) {
	return s.active.ListSessions(now, ttlSeconds)
}

func (s *TieredStore) GetSession(sessionID core.SessionId) (*core.SessionRecord, error) {
	return s.active.GetSession(sessionID)
}

func (s *TieredStore) VerifySessionSecret(sessionID core.SessionId, secret core.SessionSecret) (bool, error) {
	return s.active.VerifySessionSecret(sessionID, secret)
}

func (s *TieredStore) Register(input core.RegisterInput) (storage.StoredRegistration, error) {
	return s.active.Register(input)
}

func (s *TieredStore) MarkSessionExited(sessionID core.SessionId, exitedAt core.TimestampMs) (bool, error) {
	return s.active.MarkSessionExited(sessionID, exitedAt)
}

// ListMessages merges active and archived conversation history scoped to q.CallerSession
// when IncludeInQueries is enabled, deduplicated by MessageId (active wins).
func (s *TieredStore) ListMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error) {
	return s.ListMessagesWithArchive(q, nil)
}

// ListMessagesWithArchive merges active and archived conversation history with an optional
// per-request includeArchive override.
func (s *TieredStore) ListMessagesWithArchive(q core.MessageHistoryQuery, includeArchive *bool) ([]core.MessageRecord, error) {
	if !query.ResolveIncludeArchive(includeArchive, s.includeInQueries) {
		return s.active.ListMessages(q)
	}
	snap, ok := s.active.(StateSnapshotter)
	if !ok {
		return nil, storage.NewUnsupportedError("tiered ListMessages requires active store implementing StateSnapshotter")
	}

	activeState := snap.State()
	normalizedThread := core.NormalizeOptionalText(q.ThreadID)
	byID := make(map[core.MessageId]core.MessageRecord)

	for _, msg := range activeState.Messages {
		if q.SinceID != nil && msg.ID.Int64() <= q.SinceID.Int64() {
			continue
		}
		if q.MatchesScopeAndFilters(msg, normalizedThread) {
			byID[msg.ID] = msg.Clone()
		}
	}

	var bounds query.ArchiveScanBounds
	if q.SinceID != nil {
		id := q.SinceID.Int64()
		bounds.SinceID = &id
	}
	if err := s.archive.Scan(bounds, func(msg core.MessageRecord) error {
		if _, exists := byID[msg.ID]; exists {
			return nil
		}
		if q.MatchesScopeAndFilters(msg, normalizedThread) {
			byID[msg.ID] = msg.Clone()
		}
		return nil
	}); err != nil {
		return nil, err
	}

	matched := make([]core.MessageRecord, 0, len(byID))
	for _, msg := range byID {
		matched = append(matched, msg)
	}
	slices.SortFunc(matched, func(a, b core.MessageRecord) int {
		return cmp.Compare(a.ID.Int64(), b.ID.Int64())
	})

	limit := q.EffectiveLimit()
	if len(matched) <= limit {
		return matched, nil
	}
	if q.SinceID != nil {
		return matched[:limit], nil
	}
	return matched[len(matched)-limit:], nil
}

// GetMessage looks up messageID in the active store first, falling back to manifest-pruned
// archive partitions when IncludeInQueries is enabled.
func (s *TieredStore) GetMessage(callerSession core.SessionId, messageID core.MessageId) (core.MessageRecord, error) {
	return s.GetMessageWithArchive(callerSession, messageID, nil)
}

// GetMessageWithArchive looks up messageID with an optional per-request includeArchive override.
func (s *TieredStore) GetMessageWithArchive(callerSession core.SessionId, messageID core.MessageId, includeArchive *bool) (core.MessageRecord, error) {
	msg, err := s.active.GetMessage(callerSession, messageID)
	if err == nil {
		return msg, nil
	}
	if !core.HasErrorCode(err, core.ErrCodeUnknownMessage) {
		return core.MessageRecord{}, err
	}
	if !query.ResolveIncludeArchive(includeArchive, s.includeInQueries) {
		return core.MessageRecord{}, err
	}

	archived, found, archiveErr := s.archive.GetMessage(messageID)
	if archiveErr != nil {
		return core.MessageRecord{}, archiveErr
	}
	if !found {
		return core.MessageRecord{}, err
	}
	if archived.FromSession != callerSession && archived.ToSession != callerSession {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			SessionID: callerSession,
			Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", callerSession),
		})
	}
	return archived.Clone(), nil
}

func (s *TieredStore) SendMessage(input core.SendMessageInput) (storage.StoredMessage, error) {
	return s.active.SendMessage(input)
}

func (s *TieredStore) SendMessagesBatch(inputs []core.SendMessageInput) ([]storage.StoredMessage, error) {
	return s.active.SendMessagesBatch(inputs)
}

// DrainUnread consults ONLY the active store; archived messages are terminal and immutable.
func (s *TieredStore) DrainUnread(sessionID core.SessionId, now core.TimestampMs, redelivery core.RedeliveryPolicy) ([]core.MessageRecord, error) {
	return s.active.DrainUnread(sessionID, now, redelivery)
}

// DrainMatchingReply consults ONLY the active store; archived messages are terminal and immutable.
func (s *TieredStore) DrainMatchingReply(
	toSession, fromSession core.SessionId,
	threadID *string,
	since, now core.TimestampMs,
	redelivery core.RedeliveryPolicy,
) (*core.MessageRecord, error) {
	return s.active.DrainMatchingReply(toSession, fromSession, threadID, since, now, redelivery)
}

// AckMessage delegates to the active store and rejects archived targets with ErrCodeArchivedReadOnly
// (or ErrCodeUnauthorizedAck if caller is not the recipient) rather than ErrCodeUnknownMessage.
func (s *TieredStore) AckMessage(input core.AckMessageInput) (core.MessageRecord, error) {
	msg, err := s.active.AckMessage(input)
	if err == nil || !core.HasErrorCode(err, core.ErrCodeUnknownMessage) {
		return msg, err
	}

	archived, found, archiveErr := s.archive.GetMessage(input.MessageID)
	if archiveErr != nil {
		return core.MessageRecord{}, archiveErr
	}
	if !found {
		return core.MessageRecord{}, err
	}
	if archived.ToSession != input.CallerSession {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedAck,
			MessageID: input.MessageID,
			SessionID: input.CallerSession,
			Message:   fmt.Sprintf("session %q is not the recipient of message %s and cannot acknowledge it", input.CallerSession, input.MessageID),
		})
	}
	return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
		Code:      core.ErrCodeArchivedReadOnly,
		MessageID: input.MessageID,
		SessionID: input.CallerSession,
		Message:   fmt.Sprintf("message %s is archived and read-only and cannot be acknowledged", input.MessageID),
	})
}

// RevokeMessage delegates to the active store and rejects archived targets with ErrCodeMessageNotRevocable
// (or ErrCodeUnauthorizedSession if caller is not the sender) rather than ErrCodeUnknownMessage.
func (s *TieredStore) RevokeMessage(fromSession core.SessionId, messageID core.MessageId, now core.TimestampMs) (core.MessageRecord, error) {
	msg, err := s.active.RevokeMessage(fromSession, messageID, now)
	if err == nil || !core.HasErrorCode(err, core.ErrCodeUnknownMessage) {
		return msg, err
	}

	archived, found, archiveErr := s.archive.GetMessage(messageID)
	if archiveErr != nil {
		return core.MessageRecord{}, archiveErr
	}
	if !found {
		return core.MessageRecord{}, err
	}
	if archived.FromSession != fromSession {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			SessionID: fromSession,
			Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", fromSession),
		})
	}
	return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
		Code:      core.ErrCodeMessageNotRevocable,
		MessageID: messageID,
		Message:   fmt.Sprintf("message %s cannot be revoked because it is archived and read-only (state %q)", messageID, archived.Status.State()),
	})
}

// Query evaluates uniform queries transparently across active and archived messages when
// q.NeedsArchive(s.includeInQueries) is true, deduplicating by MessageId (active wins).
// Archive I/O is skipped completely when include_archive resolves to false, when the view
// does not read archived messages, or when filters request only live delivery states.
func (s *TieredStore) Query(q query.Query, ctx query.StorageQueryContext) (query.QueryResponse, error) {
	if err := q.Validate(); err != nil {
		return query.QueryResponse{}, storage.NewDomainError(err)
	}
	if !q.NeedsArchive(s.includeInQueries) {
		return s.active.Query(q, ctx)
	}

	bounds := query.ArchiveScanBoundsFromQuery(q, ctx.Now)
	if bounds.IsEmpty() {
		return s.active.Query(q, ctx)
	}

	snap, ok := s.active.(StateSnapshotter)
	if !ok {
		return query.QueryResponse{}, storage.NewUnsupportedError("tiered Query requires active store implementing StateSnapshotter")
	}

	merged := snap.State()
	if err := s.archive.Scan(bounds, func(msg core.MessageRecord) error {
		if _, exists := merged.Messages[msg.ID]; !exists {
			merged.Messages[msg.ID] = msg
		}
		return nil
	}); err != nil {
		return query.QueryResponse{}, err
	}

	resp, err := query.Evaluate(merged, q, ctx)
	if err != nil {
		return query.QueryResponse{}, storage.NewDomainError(err)
	}
	return resp, nil
}

func (s *TieredStore) CallerAwareness(req query.CallerAwarenessRequest) (query.RawCallerAwareness, error) {
	return s.active.CallerAwareness(req)
}

func (s *TieredStore) MarkOutboundUnreadSurfaced(fromSession core.SessionId, messageIDs []core.MessageId, now core.TimestampMs) (int, error) {
	return s.active.MarkOutboundUnreadSurfaced(fromSession, messageIDs, now)
}

func (s *TieredStore) ClaimResolvedOutboundUnreads(fromSession core.SessionId, now core.TimestampMs) ([]query.ResolvedOutboundSummary, error) {
	return s.active.ClaimResolvedOutboundUnreads(fromSession, now)
}

func (s *TieredStore) ClaimDueUnreadAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	return s.active.ClaimDueUnreadAlerts(now, limit)
}

func (s *TieredStore) ClaimDueAckExpiryAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	return s.active.ClaimDueAckExpiryAlerts(now, limit)
}

func (s *TieredStore) ClaimAndEnqueueDueAlerts(kind alerts.AlertSweepKind, ctx storage.AlertSweepContext) (alerts.AlertSweepOutcome, error) {
	return s.active.ClaimAndEnqueueDueAlerts(kind, ctx)
}

func (s *TieredStore) PruneExpired(now core.TimestampMs, ttlSeconds uint64) (int, error) {
	return s.active.PruneExpired(now, ttlSeconds)
}

func (s *TieredStore) LoadMcpSession(mcpSessionID string) (*storage.StoredMcpSession, error) {
	return s.active.LoadMcpSession(mcpSessionID)
}

func (s *TieredStore) SaveMcpSession(session storage.StoredMcpSession) error {
	return s.active.SaveMcpSession(session)
}

func (s *TieredStore) BindMcpSession(mcpSessionID string, boundSessionID core.SessionId, sessionEpoch uint64, updatedAtMs core.TimestampMs) error {
	return s.active.BindMcpSession(mcpSessionID, boundSessionID, sessionEpoch, updatedAtMs)
}

func (s *TieredStore) DeleteMcpSession(mcpSessionID string) error {
	return s.active.DeleteMcpSession(mcpSessionID)
}

func (s *TieredStore) CountMcpSessionsForBinding(sessionID core.SessionId, sessionEpoch uint64) (int, error) {
	return s.active.CountMcpSessionsForBinding(sessionID, sessionEpoch)
}

func (s *TieredStore) PruneDetachedMcpSessions(now core.TimestampMs, ttlSeconds uint64, maxDetached int) (int, error) {
	return s.active.PruneDetachedMcpSessions(now, ttlSeconds, maxDetached)
}

func (s *TieredStore) RecordFederatedOutbound(input storage.RecordFederatedOutboundInput) (storage.StoredMessage, error) {
	return s.active.RecordFederatedOutbound(input)
}

func (s *TieredStore) PromoteFederatedOutboundToPending(originNode core.NodeId, envelopeID core.EnvelopeId) (storage.FederatedStateOutcome, error) {
	return s.active.PromoteFederatedOutboundToPending(originNode, envelopeID)
}

func (s *TieredStore) IngestFederatedMessage(input storage.IngestFederatedMessageInput) (storage.StoredMessage, error) {
	return s.active.IngestFederatedMessage(input)
}

func (s *TieredStore) ApplyFederatedDeliveryReceipt(input storage.ApplyFederatedDeliveryReceiptInput) (storage.FederatedStateOutcome, error) {
	return s.active.ApplyFederatedDeliveryReceipt(input)
}

func (s *TieredStore) ApplyFederatedAck(input storage.ApplyFederatedAckInput) (storage.FederatedStateOutcome, error) {
	return s.active.ApplyFederatedAck(input)
}

func (s *TieredStore) ApplyFederatedRevoke(input storage.ApplyFederatedRevokeInput) (storage.FederatedStateOutcome, error) {
	return s.active.ApplyFederatedRevoke(input)
}
