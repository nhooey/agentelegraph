package storage

import (
	"cmp"
	"fmt"
	"maps"
	"slices"
	"strings"
	"sync"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

type federationIndexKey struct {
	originNode core.NodeId
	envelopeID core.EnvelopeId
}

type idempotencyIndexKey struct {
	fromSession core.SessionId
	key         core.IdempotencyKey
}

// StateEngine implements BrokerStore over a synchronized core.BrokerState, MCP session
// table, and O(1) secondary lookup indexes. Both InMemoryStore and BboltStore embed
// *StateEngine so every domain mutation is planned once into a minimal StateDelta without
// O(N) full-state cloning and applied in O(|delta|) time only after durable commit succeeds.
type StateEngine struct {
	mu          sync.RWMutex
	state       core.BrokerState
	mcpSessions map[string]StoredMcpSession
	fedIndex    map[federationIndexKey]core.MessageId
	idemIndex   map[idempotencyIndexKey]core.MessageId
	commitDelta func(StateDelta) error
	fedLookup   FederationLookupFunc
}

var _ BrokerStore = (*StateEngine)(nil)

// NewStateEngine returns an initialized empty StateEngine with optional persistence hooks.
func NewStateEngine(hooks StateEngineHooks) *StateEngine {
	return &StateEngine{
		state:       core.NewBrokerState(),
		mcpSessions: map[string]StoredMcpSession{},
		fedIndex:    map[federationIndexKey]core.MessageId{},
		idemIndex:   map[idempotencyIndexKey]core.MessageId{},
		commitDelta: hooks.CommitDelta,
		fedLookup:   hooks.LookupFederation,
	}
}

// WithRLock runs fn while holding the engine's read lock, passing a read-only view of
// BrokerState without cloning. Callers must not mutate maps or records in state.
func (e *StateEngine) WithRLock(fn func(state core.BrokerState) error) error {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return fn(e.state)
}

// WithLock runs fn while holding the engine's exclusive write lock, passing a read-only
// view of BrokerState. Mutations must be applied via CommitDeltaLocked.
func (e *StateEngine) WithLock(fn func(state core.BrokerState) error) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	return fn(e.state)
}

// ResetFromHydrated replaces in-memory state from hydrated persistence data and rebuilds
// secondary lookup indexes deterministically in ascending MessageId order.
func (e *StateEngine) ResetFromHydrated(state core.BrokerState, mcpSessions map[string]StoredMcpSession) {
	e.mu.Lock()
	defer e.mu.Unlock()

	if state.Sessions == nil {
		state.Sessions = map[core.SessionId]core.SessionRecord{}
	}
	if state.SessionSecrets == nil {
		state.SessionSecrets = map[core.SessionId]core.SessionSecret{}
	}
	if state.Messages == nil {
		state.Messages = map[core.MessageId]core.MessageRecord{}
	}
	if state.ProtectedSessions == nil {
		state.ProtectedSessions = map[core.SessionId]struct{}{}
	}
	if state.NextMessageID < 1 {
		state.NextMessageID = 1
	}
	if mcpSessions == nil {
		mcpSessions = map[string]StoredMcpSession{}
	}

	e.state = state
	e.mcpSessions = mcpSessions
	e.fedIndex = make(map[federationIndexKey]core.MessageId)
	e.idemIndex = make(map[idempotencyIndexKey]core.MessageId)

	ids := make([]core.MessageId, 0, len(state.Messages))
	for id := range state.Messages {
		ids = append(ids, id)
	}
	slices.SortFunc(ids, func(a, b core.MessageId) int {
		return cmp.Compare(a.Int64(), b.Int64())
	})
	for _, id := range ids {
		msg := state.Messages[id]
		if msg.OriginNode != nil && msg.EnvelopeID != nil {
			fk := federationIndexKey{originNode: *msg.OriginNode, envelopeID: *msg.EnvelopeID}
			if _, exists := e.fedIndex[fk]; !exists {
				e.fedIndex[fk] = id
			}
		}
		if msg.IdempotencyKey != nil {
			ik := idempotencyIndexKey{fromSession: msg.FromSession, key: *msg.IdempotencyKey}
			if _, exists := e.idemIndex[ik]; !exists {
				e.idemIndex[ik] = id
			}
		}
	}
}

// AddProtectedSessions marks session IDs that PruneExpired must never remove.
func (e *StateEngine) AddProtectedSessions(sessions map[core.SessionId]struct{}) {
	e.mu.Lock()
	defer e.mu.Unlock()
	for id := range sessions {
		e.state.ProtectedSessions[id] = struct{}{}
	}
}

// State returns a deep clone of the synchronized core.BrokerState snapshot.
func (e *StateEngine) State() core.BrokerState {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.state.Clone()
}

// HealthCheck reports healthy for in-memory operation; durable stores override this method.
func (e *StateEngine) HealthCheck() error {
	return nil
}

// CommitDeltaLocked persists delta via the configured CommitDelta hook (if any) and applies
// it to in-memory state in O(|delta|) time. Caller must already hold e.mu.Lock().
func (e *StateEngine) CommitDeltaLocked(delta StateDelta) error {
	if e.commitDelta != nil {
		if err := e.commitDelta(delta); err != nil {
			return err
		}
	}
	e.applyLocked(delta)
	return nil
}

// LookupMessageByIDLocked looks up a message by ID without cloning. Caller must hold e.mu.
func (e *StateEngine) LookupMessageByIDLocked(id core.MessageId) (core.MessageRecord, bool) {
	msg, ok := e.state.Messages[id]
	return msg, ok
}

// LookupByOriginEnvelopeLocked resolves a persisted message by (originNode, envelopeID)
// in O(1) from the in-memory federation index. Caller must hold e.mu.
func (e *StateEngine) LookupByOriginEnvelopeLocked(originNode core.NodeId, envelopeID core.EnvelopeId) (core.MessageRecord, bool) {
	fk := federationIndexKey{originNode: originNode, envelopeID: envelopeID}
	id, ok := e.fedIndex[fk]
	if !ok {
		return core.MessageRecord{}, false
	}
	msg, ok := e.state.Messages[id]
	if !ok {
		return core.MessageRecord{}, false
	}
	return msg, true
}

// PlanDeleteMessagesLocked computes a targeted delete delta for ids without mutating state.
// Caller must hold e.mu.Lock().
func (e *StateEngine) PlanDeleteMessagesLocked(ids []core.MessageId) (int, StateDelta) {
	if len(ids) == 0 {
		return 0, StateDelta{}
	}
	seen := make(map[core.MessageId]struct{}, len(ids))
	deleted := make([]core.MessageRecord, 0, len(ids))
	for _, id := range ids {
		if _, dup := seen[id]; dup {
			continue
		}
		seen[id] = struct{}{}
		if msg, ok := e.state.Messages[id]; ok {
			deleted = append(deleted, msg)
		}
	}
	if len(deleted) == 0 {
		return 0, StateDelta{}
	}
	return len(deleted), StateDelta{DeleteMessages: deleted}
}

func (e *StateEngine) applyLocked(delta StateDelta) {
	if delta.IsEmpty() {
		return
	}
	for _, sw := range delta.PutSessions {
		e.state.Sessions[sw.Record.SessionID] = sw.Record.Clone()
		if sw.Protected {
			e.state.ProtectedSessions[sw.Record.SessionID] = struct{}{}
		}
	}
	for _, id := range delta.DeleteSessions {
		delete(e.state.Sessions, id)
	}
	for id, secret := range delta.PutSecrets {
		e.state.SessionSecrets[id] = secret
	}
	for _, id := range delta.DeleteSecrets {
		delete(e.state.SessionSecrets, id)
	}
	for _, msg := range delta.PutMessages {
		if prev, existed := e.state.Messages[msg.ID]; existed {
			e.unindexMessageLocked(prev)
		}
		cloned := msg.Clone()
		e.state.Messages[cloned.ID] = cloned
		e.indexMessageLocked(cloned)
	}
	for _, msg := range delta.DeleteMessages {
		cur, existed := e.state.Messages[msg.ID]
		if !existed {
			cur = msg
		}
		delete(e.state.Messages, msg.ID)
		e.unindexMessageLocked(cur)
	}
	for _, rec := range delta.PutMcpSessions {
		e.mcpSessions[rec.McpSessionID] = cloneStoredMcpSession(rec)
	}
	for _, id := range delta.DeleteMcpSessions {
		delete(e.mcpSessions, id)
	}
	if delta.NextMessageID != nil {
		e.state.NextMessageID = *delta.NextMessageID
	}
}

func (e *StateEngine) indexMessageLocked(msg core.MessageRecord) {
	if msg.OriginNode != nil && msg.EnvelopeID != nil {
		fk := federationIndexKey{originNode: *msg.OriginNode, envelopeID: *msg.EnvelopeID}
		e.fedIndex[fk] = msg.ID
	}
	if msg.IdempotencyKey != nil {
		ik := idempotencyIndexKey{fromSession: msg.FromSession, key: *msg.IdempotencyKey}
		e.idemIndex[ik] = msg.ID
	}
}

func (e *StateEngine) unindexMessageLocked(msg core.MessageRecord) {
	if msg.OriginNode != nil && msg.EnvelopeID != nil {
		fk := federationIndexKey{originNode: *msg.OriginNode, envelopeID: *msg.EnvelopeID}
		if curID, ok := e.fedIndex[fk]; ok && curID == msg.ID {
			delete(e.fedIndex, fk)
		}
	}
	if msg.IdempotencyKey != nil {
		ik := idempotencyIndexKey{fromSession: msg.FromSession, key: *msg.IdempotencyKey}
		if curID, ok := e.idemIndex[ik]; ok && curID == msg.ID {
			delete(e.idemIndex, ik)
		}
	}
}

func (e *StateEngine) lookupFederationLocked(originNode core.NodeId, envelopeID core.EnvelopeId) (core.MessageRecord, bool, error) {
	if e.fedLookup != nil {
		return e.fedLookup(originNode, envelopeID)
	}
	msg, ok := e.LookupByOriginEnvelopeLocked(originNode, envelopeID)
	return msg, ok, nil
}

func (e *StateEngine) lookupByIdempotencyKeyLocked(from core.SessionId, key core.IdempotencyKey) (core.MessageRecord, bool) {
	ik := idempotencyIndexKey{fromSession: from, key: key}
	id, ok := e.idemIndex[ik]
	if !ok {
		return core.MessageRecord{}, false
	}
	msg, ok := e.state.Messages[id]
	if !ok {
		return core.MessageRecord{}, false
	}
	return msg, true
}

func (e *StateEngine) planTouchSessionLocked(sessionID core.SessionId, now core.TimestampMs) (SessionWrite, bool) {
	rec, ok := e.state.Sessions[sessionID]
	if !ok {
		return SessionWrite{}, false
	}
	changed := false
	updated := rec
	if now.Int64() > updated.LastSeenAt.Int64() {
		updated.LastSeenAt = now
		changed = true
	}
	if updated.ExitedAt != nil {
		updated.ExitedAt = nil
		changed = true
	}
	if !changed {
		return SessionWrite{}, false
	}
	_, protected := e.state.ProtectedSessions[sessionID]
	return SessionWrite{Record: updated.Clone(), Protected: protected}, true
}

// --- Session operations ---

func (e *StateEngine) ListSessions(now core.TimestampMs, ttlSeconds uint64) ([]core.PeerSummary, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.state.ListSessions(now, ttlSeconds), nil
}

func (e *StateEngine) GetSession(sessionID core.SessionId) (*core.SessionRecord, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	rec, ok := e.state.Sessions[sessionID]
	if !ok {
		return nil, nil
	}
	cp := rec.Clone()
	return &cp, nil
}

func (e *StateEngine) VerifySessionSecret(sessionID core.SessionId, secret core.SessionSecret) (bool, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.state.VerifySessionSecret(sessionID, secret), nil
}

func (e *StateEngine) Register(input core.RegisterInput) (StoredRegistration, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	outcome, err := e.state.PlanRegister(input)
	if err != nil {
		return StoredRegistration{}, NewDomainError(err)
	}
	_, wasProtected := e.state.ProtectedSessions[outcome.Session.SessionID]
	protected := input.StaticIdentity != nil || wasProtected

	delta := StateDelta{
		PutSessions: []SessionWrite{{Record: outcome.Session.Clone(), Protected: protected}},
		PutSecrets:  map[core.SessionId]core.SessionSecret{outcome.Session.SessionID: outcome.SessionSecret},
	}
	if outcome.Created || outcome.SupersededExisting {
		for k, stored := range e.mcpSessions {
			if stored.BoundSessionID != nil && *stored.BoundSessionID == outcome.Session.SessionID {
				delta.DeleteMcpSessions = append(delta.DeleteMcpSessions, k)
			}
		}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return StoredRegistration{}, err
	}
	return StoredRegistration{
		Session:            outcome.Session.Clone(),
		SessionSecret:      outcome.SessionSecret,
		Created:            outcome.Created,
		SupersededExisting: outcome.SupersededExisting,
	}, nil
}

func (e *StateEngine) MarkSessionExited(sessionID core.SessionId, exitedAt core.TimestampMs) (bool, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	rec, ok := e.state.Sessions[sessionID]
	if !ok {
		return false, nil
	}
	updated := rec.Clone()
	ts := exitedAt
	updated.ExitedAt = &ts
	_, protected := e.state.ProtectedSessions[sessionID]
	if err := e.CommitDeltaLocked(StateDelta{
		PutSessions: []SessionWrite{{Record: updated, Protected: protected}},
	}); err != nil {
		return false, err
	}
	return true, nil
}

func (e *StateEngine) PruneExpired(now core.TimestampMs, ttlSeconds uint64) (int, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	cutoff := now.SaturatingSubSecs(ttlSeconds)
	expired := make(map[core.SessionId]struct{})
	for id, session := range e.state.Sessions {
		if session.LastSeenAt.Int64() < cutoff.Int64() && session.Vendor.String() != "static" {
			if _, protected := e.state.ProtectedSessions[id]; !protected {
				expired[id] = struct{}{}
			}
		}
	}
	if len(expired) == 0 {
		return 0, nil
	}

	var delta StateDelta
	delta.DeleteSessions = make([]core.SessionId, 0, len(expired))
	delta.DeleteSecrets = make([]core.SessionId, 0, len(expired))
	for id := range expired {
		delta.DeleteSessions = append(delta.DeleteSessions, id)
		delta.DeleteSecrets = append(delta.DeleteSecrets, id)
	}
	for _, msg := range e.state.Messages {
		if _, gone := expired[msg.ToSession]; gone {
			delta.DeleteMessages = append(delta.DeleteMessages, msg)
		}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return 0, err
	}
	return len(expired), nil
}

// --- Message and query operations ---

func (e *StateEngine) ListMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return e.state.MessageHistory(q), nil
}

func (e *StateEngine) GetMessage(callerSession core.SessionId, messageID core.MessageId) (core.MessageRecord, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	msg, ok := e.state.Messages[messageID]
	if !ok {
		return core.MessageRecord{}, NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnknownMessage,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s was not found", messageID),
		})
	}
	if msg.FromSession != callerSession && msg.ToSession != callerSession {
		return core.MessageRecord{}, NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			SessionID: callerSession,
			Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", callerSession),
		})
	}
	return msg.Clone(), nil
}

func (e *StateEngine) SendMessage(input core.SendMessageInput) (StoredMessage, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	outcome, err := e.state.PlanSendMessageWithIdempotency(input, e.state.NextMessageID, e.lookupByIdempotencyKeyLocked)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}

	var delta StateDelta
	if !outcome.Deduplicated {
		delta.PutMessages = []core.MessageRecord{outcome.Message.Clone()}
		nextID := outcome.Message.ID.Int64() + 1
		delta.NextMessageID = &nextID
	}
	if sw, changed := e.planTouchSessionLocked(input.FromSession, input.Now); changed {
		delta.PutSessions = []SessionWrite{sw}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return StoredMessage{}, err
	}
	return StoredMessage{
		Message:      outcome.Message.Clone(),
		Deduplicated: outcome.Deduplicated,
	}, nil
}

func (e *StateEngine) SendMessagesBatch(inputs []core.SendMessageInput) ([]StoredMessage, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if len(inputs) == 0 {
		return []StoredMessage{}, nil
	}

	stagedNextID := max(e.state.NextMessageID, 1)
	stagedIdem := make(map[idempotencyIndexKey]core.MessageRecord)
	stagedSessions := make(map[core.SessionId]core.SessionRecord)
	putMessages := make([]core.MessageRecord, 0, len(inputs))
	results := make([]StoredMessage, 0, len(inputs))

	lookupIdem := func(from core.SessionId, key core.IdempotencyKey) (core.MessageRecord, bool) {
		ik := idempotencyIndexKey{fromSession: from, key: key}
		if staged, ok := stagedIdem[ik]; ok {
			return staged, true
		}
		return e.lookupByIdempotencyKeyLocked(from, key)
	}

	for _, in := range inputs {
		outcome, err := e.state.PlanSendMessageWithIdempotency(in, stagedNextID, lookupIdem)
		if err != nil {
			return nil, NewDomainError(err)
		}
		if !outcome.Deduplicated {
			putMessages = append(putMessages, outcome.Message.Clone())
			stagedNextID = outcome.Message.ID.Int64() + 1
			if outcome.Message.IdempotencyKey != nil {
				ik := idempotencyIndexKey{
					fromSession: outcome.Message.FromSession,
					key:         *outcome.Message.IdempotencyKey,
				}
				stagedIdem[ik] = outcome.Message
			}
		}
		if rec, ok := stagedSessions[in.FromSession]; ok {
			if in.Now.Int64() > rec.LastSeenAt.Int64() {
				rec.LastSeenAt = in.Now
			}
			rec.ExitedAt = nil
			stagedSessions[in.FromSession] = rec
		} else if existing, ok := e.state.Sessions[in.FromSession]; ok {
			rec := existing
			if in.Now.Int64() > rec.LastSeenAt.Int64() {
				rec.LastSeenAt = in.Now
			}
			rec.ExitedAt = nil
			stagedSessions[in.FromSession] = rec
		}
		results = append(results, StoredMessage{
			Message:      outcome.Message.Clone(),
			Deduplicated: outcome.Deduplicated,
		})
	}

	var delta StateDelta
	delta.PutMessages = putMessages
	if len(putMessages) > 0 && stagedNextID != e.state.NextMessageID {
		delta.NextMessageID = &stagedNextID
	}
	for id, rec := range stagedSessions {
		prev := e.state.Sessions[id]
		if prev.LastSeenAt != rec.LastSeenAt || (prev.ExitedAt != nil) != (rec.ExitedAt != nil) {
			_, protected := e.state.ProtectedSessions[id]
			delta.PutSessions = append(delta.PutSessions, SessionWrite{
				Record:    rec.Clone(),
				Protected: protected,
			})
		}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return nil, err
	}
	return results, nil
}

func (e *StateEngine) DrainUnread(sessionID core.SessionId, now core.TimestampMs, redelivery core.RedeliveryPolicy) ([]core.MessageRecord, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	outcome := e.state.PlanDrainUnread(sessionID, now, redelivery)
	var delta StateDelta
	if len(outcome.Delivered) > 0 {
		delta.PutMessages = make([]core.MessageRecord, len(outcome.Delivered))
		for i, msg := range outcome.Delivered {
			delta.PutMessages[i] = msg.Clone()
		}
	}
	if sw, changed := e.planTouchSessionLocked(sessionID, now); changed {
		delta.PutSessions = []SessionWrite{sw}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return nil, err
	}
	return outcome.Delivered, nil
}

func (e *StateEngine) DrainMatchingReply(
	toSession, fromSession core.SessionId,
	threadID *string,
	since, now core.TimestampMs,
	redelivery core.RedeliveryPolicy,
) (*core.MessageRecord, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	outcome := e.state.PlanDrainMatchingReply(toSession, fromSession, threadID, since, now, redelivery)
	var delta StateDelta
	if outcome.Reply != nil {
		delta.PutMessages = []core.MessageRecord{outcome.Reply.Clone()}
	}
	if sw, changed := e.planTouchSessionLocked(toSession, now); changed {
		delta.PutSessions = []SessionWrite{sw}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return nil, err
	}
	return outcome.Reply, nil
}

func (e *StateEngine) AckMessage(input core.AckMessageInput) (core.MessageRecord, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	outcome, err := e.state.PlanAckMessage(input)
	if err != nil {
		return core.MessageRecord{}, NewDomainError(err)
	}
	delta := StateDelta{
		PutMessages: []core.MessageRecord{outcome.Message.Clone()},
	}
	if sw, changed := e.planTouchSessionLocked(input.CallerSession, input.Now); changed {
		delta.PutSessions = []SessionWrite{sw}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return core.MessageRecord{}, err
	}
	return outcome.Message.Clone(), nil
}

func (e *StateEngine) RevokeMessage(fromSession core.SessionId, messageID core.MessageId, now core.TimestampMs) (core.MessageRecord, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	outcome, err := e.state.PlanRevokeMessage(fromSession, messageID, now)
	if err != nil {
		return core.MessageRecord{}, NewDomainError(err)
	}
	delta := StateDelta{
		PutMessages: []core.MessageRecord{outcome.Message.Clone()},
	}
	if sw, changed := e.planTouchSessionLocked(fromSession, now); changed {
		delta.PutSessions = []SessionWrite{sw}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return core.MessageRecord{}, err
	}
	return outcome.Message.Clone(), nil
}

func (e *StateEngine) Query(q query.Query, ctx query.StorageQueryContext) (query.QueryResponse, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	resp, err := query.Evaluate(e.state, q, ctx)
	if err != nil {
		return query.QueryResponse{}, NewDomainError(err)
	}
	return resp, nil
}

func (e *StateEngine) CallerAwareness(req query.CallerAwarenessRequest) (query.RawCallerAwareness, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	return query.EvaluateCallerAwareness(e.state, req), nil
}

func (e *StateEngine) MarkOutboundUnreadSurfaced(fromSession core.SessionId, messageIDs []core.MessageId, now core.TimestampMs) (int, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if len(messageIDs) == 0 {
		return 0, nil
	}
	seen := make(map[core.MessageId]struct{}, len(messageIDs))
	putMessages := make([]core.MessageRecord, 0, len(messageIDs))
	for _, id := range messageIDs {
		if _, dup := seen[id]; dup {
			continue
		}
		seen[id] = struct{}{}
		msg, ok := e.state.Messages[id]
		if !ok || msg.FromSession != fromSession || msg.UnreadSurfacedAt != nil {
			continue
		}
		if !msg.Status.IsPending() && !msg.Status.IsQueuedForPeer() {
			continue
		}
		updated := msg.Clone()
		ts := now
		updated.UnreadSurfacedAt = &ts
		putMessages = append(putMessages, updated)
	}
	if len(putMessages) == 0 {
		return 0, nil
	}
	if err := e.CommitDeltaLocked(StateDelta{PutMessages: putMessages}); err != nil {
		return 0, err
	}
	return len(putMessages), nil
}

func (e *StateEngine) ClaimResolvedOutboundUnreads(fromSession core.SessionId, now core.TimestampMs) ([]query.ResolvedOutboundSummary, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	candidates := make([]core.MessageRecord, 0)
	for _, msg := range e.state.Messages {
		if msg.FromSession != fromSession || msg.UnreadSurfacedAt == nil || msg.UnreadResolvedNotifiedAt != nil {
			continue
		}
		if msg.Status.IsDelivered() || msg.Status.IsRevoked() {
			candidates = append(candidates, msg)
		}
	}
	if len(candidates) == 0 {
		return []query.ResolvedOutboundSummary{}, nil
	}
	slices.SortFunc(candidates, func(a, b core.MessageRecord) int {
		return cmp.Compare(a.ID.Int64(), b.ID.Int64())
	})

	resolved := make([]query.ResolvedOutboundSummary, 0, len(candidates))
	putMessages := make([]core.MessageRecord, 0, len(candidates))
	for _, msg := range candidates {
		var summary query.ResolvedOutboundSummary
		if msg.Status.IsDelivered() {
			waited := core.ElapsedMsSince(*msg.Status.DeliveredAt(), msg.CreatedAt) / 1_000
			summary = query.ResolvedOutboundSummary{
				MessageID:     msg.ID,
				ToSession:     msg.ToSession,
				ThreadID:      cloneStringPtr(msg.ThreadID),
				State:         query.ResolvedOutboundDelivered,
				WaitedSeconds: &waited,
			}
		} else {
			summary = query.ResolvedOutboundSummary{
				MessageID:     msg.ID,
				ToSession:     msg.ToSession,
				ThreadID:      cloneStringPtr(msg.ThreadID),
				State:         query.ResolvedOutboundRevoked,
				WaitedSeconds: nil,
			}
		}
		resolved = append(resolved, summary)
		updated := msg.Clone()
		ts := now
		updated.UnreadResolvedNotifiedAt = &ts
		putMessages = append(putMessages, updated)
	}
	if err := e.CommitDeltaLocked(StateDelta{PutMessages: putMessages}); err != nil {
		return nil, err
	}
	return resolved, nil
}

func (e *StateEngine) ClaimAndEnqueueDueAlerts(kind alerts.AlertSweepKind, ctx AlertSweepContext) (alerts.AlertSweepOutcome, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if ctx.Limit <= 0 {
		return alerts.AlertSweepOutcome{}, nil
	}

	candidates := make([]core.MessageRecord, 0)
	for _, msg := range e.state.Messages {
		switch kind {
		case alerts.AlertSweepUnreadTimeout:
			if (msg.Status.IsPending() || msg.Status.IsQueuedForPeer()) &&
				msg.UnreadAlertAt != nil &&
				msg.UnreadAlertAt.Int64() <= ctx.Now.Int64() &&
				msg.UnreadAlertSentAt == nil {
				candidates = append(candidates, msg)
			}
		case alerts.AlertSweepAckExpiry:
			if msg.Status.IsDelivered() &&
				msg.RequireAck &&
				msg.AckState == core.AckStateStarted &&
				msg.AckDeadlineAtMs != nil &&
				msg.AckDeadlineAtMs.Int64() <= ctx.Now.Int64() &&
				msg.AckExpiryAlertSentAt == nil {
				candidates = append(candidates, msg)
			}
		}
	}
	if len(candidates) == 0 {
		return alerts.AlertSweepOutcome{}, nil
	}

	slices.SortFunc(candidates, func(a, b core.MessageRecord) int {
		var ta, tb int64
		if kind == alerts.AlertSweepUnreadTimeout {
			ta, tb = a.UnreadAlertAt.Int64(), b.UnreadAlertAt.Int64()
		} else {
			ta, tb = a.AckDeadlineAtMs.Int64(), b.AckDeadlineAtMs.Int64()
		}
		if c := cmp.Compare(ta, tb); c != 0 {
			return c
		}
		return cmp.Compare(a.ID.Int64(), b.ID.Int64())
	})
	if len(candidates) > ctx.Limit {
		candidates = candidates[:ctx.Limit]
	}

	stagedMsgs := make(map[core.MessageId]core.MessageRecord, len(candidates)*2)
	claimed := make([]core.MessageRecord, 0, len(candidates))
	for _, msg := range candidates {
		updated := msg.Clone()
		ts := ctx.Now
		if kind == alerts.AlertSweepUnreadTimeout {
			updated.UnreadAlertSentAt = &ts
		} else {
			updated.AckExpiryAlertSentAt = &ts
		}
		stagedMsgs[updated.ID] = updated.Clone()
		claimed = append(claimed, updated)
	}

	stagedNextID := max(e.state.NextMessageID, 1)
	stagedIdem := make(map[idempotencyIndexKey]core.MessageRecord)
	stagedSessions := make(map[core.SessionId]core.SessionRecord)
	lookupIdem := func(from core.SessionId, key core.IdempotencyKey) (core.MessageRecord, bool) {
		ik := idempotencyIndexKey{fromSession: from, key: key}
		if staged, ok := stagedIdem[ik]; ok {
			return staged, true
		}
		return e.lookupByIdempotencyKeyLocked(from, key)
	}

	outcome := alerts.AlertSweepOutcome{
		ClaimedCount: len(claimed),
		Enqueued:     make([]core.MessageRecord, 0, len(claimed)),
	}
	for _, original := range claimed {
		var senderPtr *core.SessionRecord
		if rec, ok := e.state.Sessions[original.FromSession]; ok {
			cp := rec.Clone()
			senderPtr = &cp
		}
		_, senderHasListener := ctx.ActiveListeners[original.FromSession]
		decision := alerts.DecideUnreadAlert(original, senderPtr, senderHasListener, ctx.Now, ctx.SessionTTLSeconds)
		if !decision.Enqueue {
			outcome.Suppressed = append(outcome.Suppressed, alerts.SuppressedAlert{
				OriginalMessageID: original.ID,
				FromSession:       original.FromSession,
				ToSession:         original.ToSession,
				Reason:            decision.SuppressionReason,
			})
			continue
		}

		recipientRec, hasRecipient := e.state.Sessions[original.ToSession]
		var recipientStatus *core.RecipientStatus
		if !query.IsRemoteRecipientSession(original.ToSession, original.Status.State(), hasRecipient) {
			var rPtr *core.SessionRecord
			if hasRecipient {
				cp := recipientRec.Clone()
				rPtr = &cp
			}
			_, recipientHasListener := ctx.ActiveListeners[original.ToSession]
			st := alerts.ClassifyLiveSessionStatus(rPtr, recipientHasListener, ctx.Now, ctx.SessionTTLSeconds)
			recipientStatus = &st
		}

		alertInput, err := kind.BuildInput(original, recipientStatus, ctx.Now)
		if err != nil {
			return alerts.AlertSweepOutcome{}, NewDomainError(err)
		}
		sent, err := e.state.PlanSendMessageWithIdempotency(alertInput, stagedNextID, lookupIdem)
		if err != nil {
			return alerts.AlertSweepOutcome{}, NewDomainError(err)
		}
		if !sent.Deduplicated {
			stagedMsgs[sent.Message.ID] = sent.Message.Clone()
			stagedNextID = sent.Message.ID.Int64() + 1
			if sent.Message.IdempotencyKey != nil {
				ik := idempotencyIndexKey{
					fromSession: sent.Message.FromSession,
					key:         *sent.Message.IdempotencyKey,
				}
				stagedIdem[ik] = sent.Message
			}
		}
		if rec, ok := stagedSessions[alertInput.FromSession]; ok {
			if ctx.Now.Int64() > rec.LastSeenAt.Int64() {
				rec.LastSeenAt = ctx.Now
				stagedSessions[alertInput.FromSession] = rec
			}
		} else if existing, ok := e.state.Sessions[alertInput.FromSession]; ok && ctx.Now.Int64() > existing.LastSeenAt.Int64() {
			rec := existing
			rec.LastSeenAt = ctx.Now
			stagedSessions[alertInput.FromSession] = rec
		}

		if kind == alerts.AlertSweepUnreadTimeout {
			if msg, ok := stagedMsgs[original.ID]; ok &&
				msg.FromSession == original.FromSession &&
				(msg.Status.IsPending() || msg.Status.IsQueuedForPeer()) &&
				msg.UnreadSurfacedAt == nil {
				ts := ctx.Now
				updated := msg.Clone()
				updated.UnreadSurfacedAt = &ts
				stagedMsgs[original.ID] = updated
			}
		}
		outcome.Enqueued = append(outcome.Enqueued, sent.Message.Clone())
	}

	var delta StateDelta
	delta.PutMessages = make([]core.MessageRecord, 0, len(stagedMsgs))
	for _, msg := range stagedMsgs {
		delta.PutMessages = append(delta.PutMessages, msg)
	}
	slices.SortFunc(delta.PutMessages, func(a, b core.MessageRecord) int {
		return cmp.Compare(a.ID.Int64(), b.ID.Int64())
	})
	if stagedNextID > e.state.NextMessageID {
		delta.NextMessageID = &stagedNextID
	}
	for id, rec := range stagedSessions {
		_, protected := e.state.ProtectedSessions[id]
		delta.PutSessions = append(delta.PutSessions, SessionWrite{
			Record:    rec.Clone(),
			Protected: protected,
		})
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return alerts.AlertSweepOutcome{}, err
	}
	return outcome, nil
}

// --- MCP transport session operations ---

func (e *StateEngine) LoadMcpSession(mcpSessionID string) (*StoredMcpSession, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	stored, ok := e.mcpSessions[mcpSessionID]
	if !ok {
		return nil, nil
	}
	cp := cloneStoredMcpSession(stored)
	return &cp, nil
}

func (e *StateEngine) SaveMcpSession(session StoredMcpSession) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	bound := cloneSessionIDPtr(session.BoundSessionID)
	epoch := session.SessionEpoch
	if bound == nil {
		if existing, ok := e.mcpSessions[session.McpSessionID]; ok {
			bound = cloneSessionIDPtr(existing.BoundSessionID)
			epoch = existing.SessionEpoch
		}
	}
	saved := StoredMcpSession{
		McpSessionID:         session.McpSessionID,
		InitializeParamsJSON: session.InitializeParamsJSON,
		BoundSessionID:       bound,
		SessionEpoch:         epoch,
		UpdatedAtMs:          session.UpdatedAtMs,
	}
	prunedIDs, overlayPruned := planPruneDetachedMcpSessions(
		e.state.Sessions,
		e.mcpSessions,
		&saved,
		session.UpdatedAtMs,
		DefaultDetachedMcpSessionTTLSeconds,
		DefaultMaxDetachedMcpSessions,
	)
	var delta StateDelta
	if !overlayPruned {
		delta.PutMcpSessions = []StoredMcpSession{saved}
	}
	delta.DeleteMcpSessions = prunedIDs
	return e.CommitDeltaLocked(delta)
}

func (e *StateEngine) BindMcpSession(
	mcpSessionID string,
	boundSessionID core.SessionId,
	sessionEpoch uint64,
	updatedAtMs core.TimestampMs,
) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	existing, ok := e.mcpSessions[mcpSessionID]
	if !ok {
		return nil
	}
	updated := cloneStoredMcpSession(existing)
	idCopy := boundSessionID
	updated.BoundSessionID = &idCopy
	updated.SessionEpoch = sessionEpoch
	updated.UpdatedAtMs = updatedAtMs
	return e.CommitDeltaLocked(StateDelta{
		PutMcpSessions: []StoredMcpSession{updated},
	})
}

func (e *StateEngine) DeleteMcpSession(mcpSessionID string) error {
	e.mu.Lock()
	defer e.mu.Unlock()
	if _, ok := e.mcpSessions[mcpSessionID]; !ok {
		return nil
	}
	return e.CommitDeltaLocked(StateDelta{
		DeleteMcpSessions: []string{mcpSessionID},
	})
}

func (e *StateEngine) CountMcpSessionsForBinding(sessionID core.SessionId, sessionEpoch uint64) (int, error) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	count := 0
	for _, stored := range e.mcpSessions {
		if stored.BoundSessionID != nil && *stored.BoundSessionID == sessionID && stored.SessionEpoch == sessionEpoch {
			count++
		}
	}
	return count, nil
}

func (e *StateEngine) PruneDetachedMcpSessions(now core.TimestampMs, ttlSeconds uint64, maxDetached int) (int, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	prunedIDs, _ := planPruneDetachedMcpSessions(e.state.Sessions, e.mcpSessions, nil, now, ttlSeconds, maxDetached)
	if len(prunedIDs) == 0 {
		return 0, nil
	}
	if err := e.CommitDeltaLocked(StateDelta{DeleteMcpSessions: prunedIDs}); err != nil {
		return 0, err
	}
	return len(prunedIDs), nil
}

func planPruneDetachedMcpSessions(
	sessions map[core.SessionId]core.SessionRecord,
	mcpSessions map[string]StoredMcpSession,
	overlay *StoredMcpSession,
	now core.TimestampMs,
	ttlSeconds uint64,
	maxDetached int,
) ([]string, bool) {
	cutoff := now.SaturatingSubSecs(ttlSeconds)
	isDetached := func(stored StoredMcpSession) bool {
		if stored.BoundSessionID == nil {
			return true
		}
		session, ok := sessions[*stored.BoundSessionID]
		if !ok {
			return true
		}
		return session.SessionEpoch != stored.SessionEpoch || session.ExitedAt != nil
	}

	type detachedEntry struct {
		updatedAt int64
		id        string
	}
	var removed []string
	overlayPruned := false
	remaining := make([]detachedEntry, 0)

	visit := func(key string, stored StoredMcpSession, isOverlay bool) {
		if !isDetached(stored) {
			return
		}
		if stored.UpdatedAtMs.Int64() < cutoff.Int64() {
			if isOverlay {
				overlayPruned = true
				if _, existed := mcpSessions[key]; existed {
					removed = append(removed, key)
				}
			} else {
				removed = append(removed, key)
			}
			return
		}
		remaining = append(remaining, detachedEntry{
			updatedAt: stored.UpdatedAtMs.Int64(),
			id:        key,
		})
	}

	for key, stored := range mcpSessions {
		if overlay != nil && key == overlay.McpSessionID {
			continue
		}
		visit(key, stored, false)
	}
	if overlay != nil {
		visit(overlay.McpSessionID, *overlay, true)
	}

	if maxDetached < 0 {
		maxDetached = 0
	}
	if len(remaining) > maxDetached {
		slices.SortFunc(remaining, func(a, b detachedEntry) int {
			if a.updatedAt > b.updatedAt {
				return -1
			}
			if a.updatedAt < b.updatedAt {
				return 1
			}
			return strings.Compare(b.id, a.id)
		})
		for _, entry := range remaining[maxDetached:] {
			if overlay != nil && entry.id == overlay.McpSessionID {
				overlayPruned = true
				if _, existed := mcpSessions[entry.id]; existed {
					removed = append(removed, entry.id)
				}
			} else {
				removed = append(removed, entry.id)
			}
		}
	}
	return removed, overlayPruned
}

// --- Federated message operations ---

func (e *StateEngine) RecordFederatedOutbound(input RecordFederatedOutboundInput) (StoredMessage, error) {
	e.mu.Lock()
	defer e.mu.Unlock()

	body, err := core.ParseMessageBody(input.Body)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	if err := core.ValidateMessageMetadata(input.Metadata); err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	threadID := core.NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := core.ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}

	if input.IdempotencyKey != nil {
		if existing, found := e.lookupByIdempotencyKeyLocked(input.FromSession, *input.IdempotencyKey); found {
			if existing.MatchesIdempotentSend(input.ToSession, body, threadID, input.RequireAck, ackTimeout) {
				var delta StateDelta
				if sw, changed := e.planTouchSessionLocked(input.FromSession, input.Now); changed {
					delta.PutSessions = []SessionWrite{sw}
				}
				if err := e.CommitDeltaLocked(delta); err != nil {
					return StoredMessage{}, err
				}
				return StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
			}
			return StoredMessage{}, NewDomainError(&core.DomainError{
				Code:      core.ErrCodeIdempotencyConflict,
				MessageID: existing.ID,
				Message:   fmt.Sprintf("idempotency_key %q was already used for message %s with a different recipient, thread, or body", *input.IdempotencyKey, existing.ID),
			})
		}
	}

	existing, found, err := e.lookupFederationLocked(input.OriginNode, input.EnvelopeID)
	if err != nil {
		return StoredMessage{}, err
	}
	if found {
		return StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
	}

	nextIDVal := max(e.state.NextMessageID, 1)
	id, err := core.NewMessageId(nextIDVal)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}

	originNode := input.OriginNode
	envelopeID := input.EnvelopeID
	var idemCopy *core.IdempotencyKey
	if input.IdempotencyKey != nil {
		k := *input.IdempotencyKey
		idemCopy = &k
	}
	var unreadAlertCopy *core.TimestampMs
	if input.UnreadAlertAt != nil {
		t := *input.UnreadAlertAt
		unreadAlertCopy = &t
	}

	msg := core.MessageRecord{
		ID:                id,
		FromSession:       input.FromSession,
		ToSession:         input.ToSession,
		ThreadID:          threadID,
		IdempotencyKey:    idemCopy,
		Body:              body.String(),
		Metadata:          cloneMetadata(input.Metadata),
		Status:            core.QueuedForPeerStatus(),
		CreatedAt:         input.Now,
		AckState:          core.AckStateUnacked,
		RequireAck:        input.RequireAck,
		AckTimeoutSeconds: ackTimeout,
		UnreadAlertAt:     unreadAlertCopy,
		OriginNode:        &originNode,
		EnvelopeID:        &envelopeID,
	}

	nextID := id.Int64() + 1
	delta := StateDelta{
		PutMessages:   []core.MessageRecord{msg.Clone()},
		NextMessageID: &nextID,
	}
	if sw, changed := e.planTouchSessionLocked(input.FromSession, input.Now); changed {
		delta.PutSessions = []SessionWrite{sw}
	}
	if err := e.CommitDeltaLocked(delta); err != nil {
		return StoredMessage{}, err
	}
	return StoredMessage{Message: msg, Deduplicated: false}, nil
}

func (e *StateEngine) PromoteFederatedOutboundToPending(originNode core.NodeId, envelopeID core.EnvelopeId) (FederatedStateOutcome, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	existing, found, err := e.lookupFederationLocked(originNode, envelopeID)
	if err != nil {
		return FederatedStateOutcome{}, err
	}
	if !found {
		return FederatedStateOutcome{Status: FederatedStateNotFound}, nil
	}
	if !existing.Status.IsQueuedForPeer() {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	nextStatus, ok := existing.Status.ConfirmPeerIngest()
	if !ok {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = nextStatus
	updated.AckDeadlineAtMs = nil
	if err := e.CommitDeltaLocked(StateDelta{PutMessages: []core.MessageRecord{updated.Clone()}}); err != nil {
		return FederatedStateOutcome{}, err
	}
	return FederatedStateOutcome{Status: FederatedStateApplied, Message: &updated}, nil
}

func (e *StateEngine) IngestFederatedMessage(input IngestFederatedMessageInput) (StoredMessage, error) {
	e.mu.Lock()
	defer e.mu.Unlock()

	body, err := core.ParseMessageBody(input.Body)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	if err := core.ValidateMessageMetadata(input.Metadata); err != nil {
		return StoredMessage{}, NewDomainError(err)
	}
	threadID := core.NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := core.ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}

	existing, found, err := e.lookupFederationLocked(input.OriginNode, input.EnvelopeID)
	if err != nil {
		return StoredMessage{}, err
	}
	if found {
		return StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
	}

	if _, ok := e.state.Sessions[input.ToSession]; !ok {
		return StoredMessage{}, NewDomainError(&core.DomainError{
			Code:    core.ErrCodeUnknownTargetSession,
			Message: fmt.Sprintf("target session %q is not registered; call `list_sessions` to see active peers", input.ToSession),
		})
	}

	nextIDVal := max(e.state.NextMessageID, 1)
	id, err := core.NewMessageId(nextIDVal)
	if err != nil {
		return StoredMessage{}, NewDomainError(err)
	}

	originNode := input.OriginNode
	envelopeID := input.EnvelopeID
	var originMsgID *core.MessageId
	if input.OriginMessageID != nil {
		m := *input.OriginMessageID
		originMsgID = &m
	}

	msg := core.MessageRecord{
		ID:                id,
		FromSession:       input.FromSession,
		ToSession:         input.ToSession,
		ThreadID:          threadID,
		Body:              body.String(),
		Metadata:          cloneMetadata(input.Metadata),
		Status:            core.PendingStatus(),
		CreatedAt:         input.Now,
		AckState:          core.AckStateUnacked,
		RequireAck:        input.RequireAck,
		AckTimeoutSeconds: ackTimeout,
		OriginNode:        &originNode,
		OriginMessageID:   originMsgID,
		EnvelopeID:        &envelopeID,
	}

	nextID := id.Int64() + 1
	if err := e.CommitDeltaLocked(StateDelta{
		PutMessages:   []core.MessageRecord{msg.Clone()},
		NextMessageID: &nextID,
	}); err != nil {
		return StoredMessage{}, err
	}
	return StoredMessage{Message: msg, Deduplicated: false}, nil
}

func (e *StateEngine) ApplyFederatedDeliveryReceipt(input ApplyFederatedDeliveryReceiptInput) (FederatedStateOutcome, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if err := ValidateFederatedRemoteNodeRequired(input.RemoteNode); err != nil {
		return FederatedStateOutcome{}, err
	}
	existing, found, err := e.lookupFederationLocked(input.OriginNode, input.EnvelopeID)
	if err != nil {
		return FederatedStateOutcome{}, err
	}
	if !found {
		return FederatedStateOutcome{Status: FederatedStateNotFound}, nil
	}
	if err := ValidateFederatedRemoteNode(existing, input.RemoteNode); err != nil {
		return FederatedStateOutcome{}, err
	}
	if existing.Status.IsDelivered() {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = core.DeliveredStatus(input.DeliveredAt)
	if updated.DeliveryAttempts < 1 {
		updated.DeliveryAttempts = 1
	}
	updated.AckDeadlineAtMs = core.NextAckDeadlineOnAck(
		core.DeliveryStateDelivered,
		updated.RequireAck,
		updated.AckTimeoutSeconds,
		updated.AckState,
		input.DeliveredAt,
	)
	updated.AckExpired = false
	if err := e.CommitDeltaLocked(StateDelta{PutMessages: []core.MessageRecord{updated.Clone()}}); err != nil {
		return FederatedStateOutcome{}, err
	}
	return FederatedStateOutcome{Status: FederatedStateApplied, Message: &updated}, nil
}

func (e *StateEngine) ApplyFederatedAck(input ApplyFederatedAckInput) (FederatedStateOutcome, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	if err := ValidateFederatedRemoteNodeRequired(input.RemoteNode); err != nil {
		return FederatedStateOutcome{}, err
	}
	existing, found, err := e.lookupFederationLocked(input.OriginNode, input.EnvelopeID)
	if err != nil {
		return FederatedStateOutcome{}, err
	}
	if !found {
		return FederatedStateOutcome{Status: FederatedStateNotFound}, nil
	}
	if err := ValidateFederatedRemoteNode(existing, input.RemoteNode); err != nil {
		return FederatedStateOutcome{}, err
	}
	ackNote, err := core.ValidateAckNote(input.AckNote)
	if err != nil {
		return FederatedStateOutcome{}, NewDomainError(err)
	}
	prevAckState := existing.AckState

	deliveredStatus := existing.Status
	attempts := existing.DeliveryAttempts
	advancedDelivery := false
	if !existing.Status.IsDelivered() {
		at := input.UpdatedAt
		if input.DeliveredAt != nil {
			at = *input.DeliveredAt
		}
		deliveredStatus = core.DeliveredStatus(at)
		if attempts < 1 {
			attempts = 1
		}
		advancedDelivery = true
	}

	nextAckState, err := core.ValidateAckTransition(deliveredStatus.State(), existing.AckState, input.AckStatus, existing.ID)
	if err != nil {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}

	if !advancedDelivery && existing.AckState == nextAckState {
		staleTimestamp := existing.AckUpdatedAtMs != nil && input.UpdatedAt.Int64() < existing.AckUpdatedAtMs.Int64()
		exactDuplicate := existing.AckUpdatedAtMs != nil &&
			existing.AckUpdatedAtMs.Int64() == input.UpdatedAt.Int64() &&
			stringPtrEqual(existing.AckNote, ackNote)
		if staleTimestamp || exactDuplicate {
			cp := existing.Clone()
			return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
		}
	}

	ackDeadline := core.NextAckDeadlineOnAck(
		deliveredStatus.State(),
		existing.RequireAck,
		existing.AckTimeoutSeconds,
		nextAckState,
		input.UpdatedAt,
	)
	updated := existing.Clone()
	updated.Status = deliveredStatus
	updated.DeliveryAttempts = attempts
	updated.AckState = nextAckState
	ts := input.UpdatedAt
	updated.AckUpdatedAtMs = &ts
	updated.AckNote = ackNote
	updated.AckDeadlineAtMs = ackDeadline
	updated.AckExpired = false
	if !nextAckState.IsTerminal() {
		updated.AckExpiryAlertSentAt = nil
	}

	if err := e.CommitDeltaLocked(StateDelta{PutMessages: []core.MessageRecord{updated.Clone()}}); err != nil {
		return FederatedStateOutcome{}, err
	}
	return FederatedStateOutcome{
		Status:           FederatedStateApplied,
		Message:          &updated,
		PreviousAckState: prevAckState,
	}, nil
}

func (e *StateEngine) ApplyFederatedRevoke(input ApplyFederatedRevokeInput) (FederatedStateOutcome, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	existing, found, err := e.lookupFederationLocked(input.OriginNode, input.EnvelopeID)
	if err != nil {
		return FederatedStateOutcome{}, err
	}
	if !found {
		return FederatedStateOutcome{Status: FederatedStateNotFound}, nil
	}
	if existing.Status.IsRevoked() || existing.Status.IsDelivered() {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	revokedStatus, ok := existing.Status.Revoke(input.RevokedAt)
	if !ok {
		cp := existing.Clone()
		return FederatedStateOutcome{Status: FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = revokedStatus
	updated.AckDeadlineAtMs = nil
	updated.AckExpired = false
	if err := e.CommitDeltaLocked(StateDelta{PutMessages: []core.MessageRecord{updated.Clone()}}); err != nil {
		return FederatedStateOutcome{}, err
	}
	return FederatedStateOutcome{Status: FederatedStateApplied, Message: &updated}, nil
}

// --- InMemoryStore ---

// InMemoryStore is an in-memory BrokerStore backed directly by StateEngine for unit and
// differential tests.
type InMemoryStore struct {
	*StateEngine
}

var _ BrokerStore = (*InMemoryStore)(nil)

// NewInMemoryStore returns an initialized empty InMemoryStore.
func NewInMemoryStore() *InMemoryStore {
	return &InMemoryStore{
		StateEngine: NewStateEngine(StateEngineHooks{}),
	}
}

// WithProtectedSessions marks session IDs that PruneExpired must never remove.
func (s *InMemoryStore) WithProtectedSessions(sessions map[core.SessionId]struct{}) *InMemoryStore {
	s.AddProtectedSessions(sessions)
	return s
}

func cloneStoredMcpSession(s StoredMcpSession) StoredMcpSession {
	out := s
	out.BoundSessionID = cloneSessionIDPtr(s.BoundSessionID)
	return out
}

func cloneSessionIDPtr(p *core.SessionId) *core.SessionId {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneStringPtr(p *string) *string {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneMetadata(m map[string]string) map[string]string {
	if m == nil {
		return map[string]string{}
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
}

func stringPtrEqual(a, b *string) bool {
	if a == nil && b == nil {
		return true
	}
	if a == nil || b == nil {
		return false
	}
	return *a == *b
}
