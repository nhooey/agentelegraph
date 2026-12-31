package bbolt

import (
	"slices"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

func (s *BboltStore) ListSessions(now core.TimestampMs, ttlSeconds uint64) ([]core.PeerSummary, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.ListSessions(now, ttlSeconds), nil
}

func (s *BboltStore) GetSession(sessionID core.SessionId) (*core.SessionRecord, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	rec, ok := s.state.Sessions[sessionID]
	if !ok {
		return nil, nil
	}
	cp := rec.Clone()
	return &cp, nil
}

func (s *BboltStore) VerifySessionSecret(sessionID core.SessionId, secret core.SessionSecret) (bool, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.VerifySessionSecret(sessionID, secret), nil
}

func (s *BboltStore) Register(input core.RegisterInput) (storage.StoredRegistration, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.Register(input)
	if err != nil {
		return storage.StoredRegistration{}, storage.NewDomainError(err)
	}
	_, protected := next.ProtectedSessions[outcome.Session.SessionID]
	delta := txDelta{
		putSessions: []sessionWrite{{record: outcome.Session, protected: protected}},
		putSecrets:  map[core.SessionId]core.SessionSecret{outcome.Session.SessionID: outcome.SessionSecret},
	}
	var nextMcp map[string]storage.StoredMcpSession
	if outcome.Created || outcome.SupersededExisting {
		for k, stored := range s.mcpSessions {
			if stored.BoundSessionID != nil && *stored.BoundSessionID == outcome.Session.SessionID {
				delta.deleteMcpSessions = append(delta.deleteMcpSessions, k)
			}
		}
		if len(delta.deleteMcpSessions) > 0 {
			nextMcp = cloneMcpSessionsMap(s.mcpSessions)
			for _, k := range delta.deleteMcpSessions {
				delete(nextMcp, k)
			}
		}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return storage.StoredRegistration{}, err
	}
	s.state = next
	if nextMcp != nil {
		s.mcpSessions = nextMcp
	}
	return storage.StoredRegistration{
		Session:            outcome.Session,
		SessionSecret:      outcome.SessionSecret,
		Created:            outcome.Created,
		SupersededExisting: outcome.SupersededExisting,
	}, nil
}

func (s *BboltStore) MarkSessionExited(sessionID core.SessionId, exitedAt core.TimestampMs) (bool, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, updated, _ := s.state.MarkSessionExited(sessionID, exitedAt)
	if !updated {
		return false, nil
	}
	rec := next.Sessions[sessionID]
	_, protected := next.ProtectedSessions[sessionID]
	if err := s.commitDeltaLocked(txDelta{
		putSessions: []sessionWrite{{record: rec, protected: protected}},
	}); err != nil {
		return false, err
	}
	s.state = next
	return true, nil
}

func (s *BboltStore) PruneExpired(now core.TimestampMs, ttlSeconds uint64) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cutoff := now.SaturatingSubSecs(ttlSeconds)
	next := s.state.Clone()
	expired := make(map[core.SessionId]struct{})
	for id, session := range next.Sessions {
		if session.LastSeenAt.Int64() < cutoff.Int64() && session.Vendor.String() != "static" {
			if _, protected := next.ProtectedSessions[id]; !protected {
				expired[id] = struct{}{}
			}
		}
	}
	if len(expired) == 0 {
		return 0, nil
	}

	var delta txDelta
	for id := range expired {
		delete(next.Sessions, id)
		delete(next.SessionSecrets, id)
		delta.deleteSessions = append(delta.deleteSessions, id)
		delta.deleteSecrets = append(delta.deleteSecrets, id)
	}
	for msgID, msg := range next.Messages {
		if _, gone := expired[msg.ToSession]; gone {
			delete(next.Messages, msgID)
			delta.deleteMessages = append(delta.deleteMessages, msg)
		}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return 0, err
	}
	s.state = next
	return len(expired), nil
}

func (s *BboltStore) LoadMcpSession(mcpSessionID string) (*storage.StoredMcpSession, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	stored, ok := s.mcpSessions[mcpSessionID]
	if !ok {
		return nil, nil
	}
	cp := cloneStoredMcpSession(stored)
	return &cp, nil
}

func (s *BboltStore) SaveMcpSession(session storage.StoredMcpSession) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	nextMcp := cloneMcpSessionsMap(s.mcpSessions)
	bound := cloneSessionIDPtr(session.BoundSessionID)
	epoch := session.SessionEpoch
	if bound == nil {
		if existing, ok := nextMcp[session.McpSessionID]; ok {
			bound = cloneSessionIDPtr(existing.BoundSessionID)
			epoch = existing.SessionEpoch
		}
	}
	saved := storage.StoredMcpSession{
		McpSessionID:         session.McpSessionID,
		InitializeParamsJSON: session.InitializeParamsJSON,
		BoundSessionID:       bound,
		SessionEpoch:         epoch,
		UpdatedAtMs:          session.UpdatedAtMs,
	}
	nextMcp[session.McpSessionID] = saved
	prunedIDs := pruneDetachedMcpSessionsInMap(
		s.state.Sessions,
		nextMcp,
		session.UpdatedAtMs,
		storage.DefaultDetachedMcpSessionTTLSeconds,
		storage.DefaultMaxDetachedMcpSessions,
	)

	var delta txDelta
	if _, stillPresent := nextMcp[session.McpSessionID]; stillPresent {
		delta.putMcpSessions = []storage.StoredMcpSession{saved}
	}
	delta.deleteMcpSessions = prunedIDs
	if err := s.commitDeltaLocked(delta); err != nil {
		return err
	}
	s.mcpSessions = nextMcp
	return nil
}

func (s *BboltStore) BindMcpSession(
	mcpSessionID string,
	boundSessionID core.SessionId,
	sessionEpoch uint64,
	updatedAtMs core.TimestampMs,
) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, ok := s.mcpSessions[mcpSessionID]
	if !ok {
		return nil
	}
	updated := cloneStoredMcpSession(existing)
	idCopy := boundSessionID
	updated.BoundSessionID = &idCopy
	updated.SessionEpoch = sessionEpoch
	updated.UpdatedAtMs = updatedAtMs
	if err := s.commitDeltaLocked(txDelta{
		putMcpSessions: []storage.StoredMcpSession{updated},
	}); err != nil {
		return err
	}
	s.mcpSessions[mcpSessionID] = updated
	return nil
}

func (s *BboltStore) DeleteMcpSession(mcpSessionID string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if _, ok := s.mcpSessions[mcpSessionID]; !ok {
		return nil
	}
	if err := s.commitDeltaLocked(txDelta{
		deleteMcpSessions: []string{mcpSessionID},
	}); err != nil {
		return err
	}
	delete(s.mcpSessions, mcpSessionID)
	return nil
}

func (s *BboltStore) CountMcpSessionsForBinding(sessionID core.SessionId, sessionEpoch uint64) (int, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	count := 0
	for _, stored := range s.mcpSessions {
		if stored.BoundSessionID != nil && *stored.BoundSessionID == sessionID && stored.SessionEpoch == sessionEpoch {
			count++
		}
	}
	return count, nil
}

func (s *BboltStore) PruneDetachedMcpSessions(now core.TimestampMs, ttlSeconds uint64, maxDetached int) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	nextMcp := cloneMcpSessionsMap(s.mcpSessions)
	prunedIDs := pruneDetachedMcpSessionsInMap(s.state.Sessions, nextMcp, now, ttlSeconds, maxDetached)
	if len(prunedIDs) == 0 {
		return 0, nil
	}
	if err := s.commitDeltaLocked(txDelta{deleteMcpSessions: prunedIDs}); err != nil {
		return 0, err
	}
	s.mcpSessions = nextMcp
	return len(prunedIDs), nil
}

func pruneDetachedMcpSessionsInMap(
	sessions map[core.SessionId]core.SessionRecord,
	mcpSessions map[string]storage.StoredMcpSession,
	now core.TimestampMs,
	ttlSeconds uint64,
	maxDetached int,
) []string {
	cutoff := now.SaturatingSubSecs(ttlSeconds)
	isDetached := func(stored storage.StoredMcpSession) bool {
		if stored.BoundSessionID == nil {
			return true
		}
		session, ok := sessions[*stored.BoundSessionID]
		if !ok {
			return true
		}
		return session.SessionEpoch != stored.SessionEpoch || session.ExitedAt != nil
	}

	var removed []string
	for key, stored := range mcpSessions {
		if isDetached(stored) && stored.UpdatedAtMs.Int64() < cutoff.Int64() {
			delete(mcpSessions, key)
			removed = append(removed, key)
		}
	}

	type detachedEntry struct {
		updatedAt int64
		id        string
	}
	remaining := make([]detachedEntry, 0)
	for key, stored := range mcpSessions {
		if isDetached(stored) {
			remaining = append(remaining, detachedEntry{
				updatedAt: stored.UpdatedAtMs.Int64(),
				id:        key,
			})
		}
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
			delete(mcpSessions, entry.id)
			removed = append(removed, entry.id)
		}
	}
	return removed
}

func clearSessionExited(state *core.BrokerState, sessionID core.SessionId, now core.TimestampMs) {
	rec, ok := state.Sessions[sessionID]
	if !ok {
		return
	}
	if now.Int64() > rec.LastSeenAt.Int64() {
		rec.LastSeenAt = now
	}
	rec.ExitedAt = nil
	state.Sessions[sessionID] = rec
}

func cloneMcpSessionsMap(src map[string]storage.StoredMcpSession) map[string]storage.StoredMcpSession {
	out := make(map[string]storage.StoredMcpSession, len(src))
	for k, v := range src {
		out[k] = cloneStoredMcpSession(v)
	}
	return out
}

func cloneStoredMcpSession(s storage.StoredMcpSession) storage.StoredMcpSession {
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
