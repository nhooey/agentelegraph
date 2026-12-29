package bbolt

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"sync"
	"time"

	bolt "go.etcd.io/bbolt"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/alerts"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const defaultOpenTimeout = 5 * time.Second

// BboltStore is a pure-Go bbolt implementation of storage.BrokerStore that serves read-only
// queries from an in-memory core.BrokerState snapshot hydrated at open and kept atomically
// synchronized via write-through bbolt.DB.Update transactions.
type BboltStore struct {
	mu          sync.RWMutex
	path        string
	opts        *bolt.Options
	db          *bolt.DB
	state       core.BrokerState
	mcpSessions map[string]storage.StoredMcpSession
}

var _ storage.BrokerStore = (*BboltStore)(nil)

// Open opens or creates a bbolt active store at path with 0o700 parent directory and 0o600
// database file permissions, initializes required buckets, validates format_version, and
// hydrates active state into core.BrokerState.
func Open(path string, opts *bolt.Options) (*BboltStore, error) {
	if strings.TrimSpace(path) == "" {
		return nil, storage.NewIoError(path, errors.New("bbolt database path must not be empty"))
	}
	parent := filepath.Dir(path)
	if parent != "" && parent != "." {
		if err := ensureOwnerOnlyDir(parent); err != nil {
			return nil, storage.NewIoError(parent, err)
		}
	}

	effectiveOpts := cloneBoltOptions(opts)
	db, err := bolt.Open(path, 0o600, effectiveOpts)
	if err != nil {
		return nil, storage.NewIoError(path, err)
	}
	if err := restrictFilePermissions(path); err != nil {
		_ = db.Close()
		return nil, err
	}

	store := &BboltStore{
		path:        path,
		opts:        effectiveOpts,
		db:          db,
		state:       core.NewBrokerState(),
		mcpSessions: map[string]storage.StoredMcpSession{},
	}
	if err := store.initAndHydrate(); err != nil {
		_ = db.Close()
		return nil, err
	}
	return store, nil
}

// Path returns the filesystem path of the bbolt database file.
func (s *BboltStore) Path() string {
	return s.path
}

// Close closes the underlying bbolt database.
func (s *BboltStore) Close() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.db == nil {
		return nil
	}
	err := s.db.Close()
	s.db = nil
	if err != nil {
		return storage.NewIoError(s.path, err)
	}
	return nil
}

// WithProtectedSessions configures session IDs (such as static identities) that PruneExpired
// must never delete.
func (s *BboltStore) WithProtectedSessions(sessions map[core.SessionId]struct{}) *BboltStore {
	s.mu.Lock()
	defer s.mu.Unlock()
	next := s.state.Clone()
	for id := range sessions {
		next.ProtectedSessions[id] = struct{}{}
	}
	s.state = next
	return s
}

// State returns a deep clone of the synchronized core.BrokerState snapshot.
func (s *BboltStore) State() core.BrokerState {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.Clone()
}

// FileSize returns the current on-disk size in bytes of the bbolt database file.
func (s *BboltStore) FileSize() (int64, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	info, err := os.Stat(s.path)
	if err != nil {
		return 0, storage.NewIoError(s.path, err)
	}
	return info.Size(), nil
}

// HealthCheck verifies the bbolt database is open and readable.
func (s *BboltStore) HealthCheck() error {
	s.mu.RLock()
	defer s.mu.RUnlock()
	if s.db == nil {
		return storage.NewIoError(s.path, errors.New("bbolt store is closed"))
	}
	if err := s.db.View(func(tx *bolt.Tx) error {
		if tx.Bucket(bucketMeta) == nil {
			return errors.New("meta bucket missing")
		}
		return nil
	}); err != nil {
		return storage.NewIoError(s.path, err)
	}
	return nil
}

func (s *BboltStore) initAndHydrate() error {
	if err := s.db.Update(func(tx *bolt.Tx) error {
		for _, name := range allBuckets {
			if _, err := tx.CreateBucketIfNotExists(name); err != nil {
				return err
			}
		}
		meta := tx.Bucket(bucketMeta)
		rawVer := meta.Get(metaKeyFormatVersion)
		if rawVer == nil {
			if err := meta.Put(metaKeyFormatVersion, encodeUint64(uint64(FormatVersion))); err != nil {
				return err
			}
		} else {
			verU64, err := decodeUint64(rawVer)
			if err != nil {
				return storage.NewSerializationError(fmt.Errorf("invalid format_version: %w", err))
			}
			found := int64(verU64)
			if found > FormatVersion {
				return storage.NewSchemaVersionTooNewError(found, FormatVersion)
			}
			if found < 1 {
				return storage.NewSerializationError(fmt.Errorf("unsupported format_version %d", found))
			}
		}
		if meta.Get(metaKeyNextMessageID) == nil {
			if err := meta.Put(metaKeyNextMessageID, encodeUint64(1)); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		var se *storage.StorageError
		if errors.As(err, &se) {
			return se
		}
		return storage.NewIoError(s.path, err)
	}

	hydrated := core.NewBrokerState()
	mcpSessions := make(map[string]storage.StoredMcpSession)
	var maxMsgID int64

	if err := s.db.View(func(tx *bolt.Tx) error {
		meta := tx.Bucket(bucketMeta)
		if rawNext := meta.Get(metaKeyNextMessageID); rawNext != nil {
			nextU64, err := decodeUint64(rawNext)
			if err != nil {
				return storage.NewSerializationError(fmt.Errorf("invalid next_message_id: %w", err))
			}
			if int64(nextU64) > hydrated.NextMessageID {
				hydrated.NextMessageID = int64(nextU64)
			}
		}

		if err := tx.Bucket(bucketSessions).ForEach(func(_, v []byte) error {
			rec, protected, err := decodeSessionRecord(v)
			if err != nil {
				return err
			}
			hydrated.Sessions[rec.SessionID] = rec
			if protected {
				hydrated.ProtectedSessions[rec.SessionID] = struct{}{}
			}
			return nil
		}); err != nil {
			return err
		}

		if err := tx.Bucket(bucketSessionSecrets).ForEach(func(k, v []byte) error {
			sessionID, err := core.ParseSessionId(string(k))
			if err != nil {
				return storage.NewSerializationError(err)
			}
			secret, err := decodeSessionSecret(v)
			if err != nil {
				return err
			}
			hydrated.SessionSecrets[sessionID] = secret
			return nil
		}); err != nil {
			return err
		}

		if err := tx.Bucket(bucketMessages).ForEach(func(k, v []byte) error {
			keyID, err := decodeMessageKey(k)
			if err != nil {
				return storage.NewSerializationError(err)
			}
			msg, err := decodeMessageRecord(v)
			if err != nil {
				return err
			}
			if msg.ID != keyID {
				return storage.NewSerializationError(fmt.Errorf("message key %s does not match record id %s", keyID, msg.ID))
			}
			hydrated.Messages[msg.ID] = msg
			if msg.ID.Int64() > maxMsgID {
				maxMsgID = msg.ID.Int64()
			}
			return nil
		}); err != nil {
			return err
		}

		if err := tx.Bucket(bucketMcpSessions).ForEach(func(_, v []byte) error {
			rec, err := decodeMcpSession(v)
			if err != nil {
				return err
			}
			mcpSessions[rec.McpSessionID] = rec
			return nil
		}); err != nil {
			return err
		}
		return nil
	}); err != nil {
		var se *storage.StorageError
		if errors.As(err, &se) {
			return se
		}
		return storage.NewIoError(s.path, err)
	}

	if maxMsgID+1 > hydrated.NextMessageID {
		hydrated.NextMessageID = maxMsgID + 1
	}
	s.state = hydrated
	s.mcpSessions = mcpSessions
	return nil
}

type txDelta struct {
	putSessions       []sessionWrite
	deleteSessions    []core.SessionId
	putSecrets        map[core.SessionId]core.SessionSecret
	deleteSecrets     []core.SessionId
	putMessages       []core.MessageRecord
	deleteMessages    []core.MessageRecord
	putMcpSessions    []storage.StoredMcpSession
	deleteMcpSessions []string
	nextMessageID     *int64
}

type sessionWrite struct {
	record    core.SessionRecord
	protected bool
}

func (d txDelta) isEmpty() bool {
	return len(d.putSessions) == 0 &&
		len(d.deleteSessions) == 0 &&
		len(d.putSecrets) == 0 &&
		len(d.deleteSecrets) == 0 &&
		len(d.putMessages) == 0 &&
		len(d.deleteMessages) == 0 &&
		len(d.putMcpSessions) == 0 &&
		len(d.deleteMcpSessions) == 0 &&
		d.nextMessageID == nil
}

func (s *BboltStore) commitDeltaLocked(delta txDelta) error {
	if s.db == nil {
		return storage.NewIoError(s.path, errors.New("bbolt store is closed"))
	}
	if delta.isEmpty() {
		return nil
	}

	type kv struct {
		key   []byte
		value []byte
	}
	sessionPuts := make([]kv, 0, len(delta.putSessions))
	for _, sw := range delta.putSessions {
		encoded, err := encodeSessionRecord(sw.record, sw.protected)
		if err != nil {
			return err
		}
		sessionPuts = append(sessionPuts, kv{
			key:   []byte(sw.record.SessionID.String()),
			value: encoded,
		})
	}
	secretPuts := make([]kv, 0, len(delta.putSecrets))
	for id, secret := range delta.putSecrets {
		encoded, err := encodeSessionSecret(secret)
		if err != nil {
			return err
		}
		secretPuts = append(secretPuts, kv{
			key:   []byte(id.String()),
			value: encoded,
		})
	}
	msgPuts := make([]kv, 0, len(delta.putMessages))
	fedPuts := make([]kv, 0)
	for _, msg := range delta.putMessages {
		encoded, err := encodeMessageRecord(msg)
		if err != nil {
			return err
		}
		msgKey := encodeMessageKey(msg.ID)
		msgPuts = append(msgPuts, kv{key: msgKey, value: encoded})
		if msg.OriginNode != nil && msg.EnvelopeID != nil {
			fedPuts = append(fedPuts, kv{
				key:   encodeFederationKey(*msg.OriginNode, *msg.EnvelopeID),
				value: msgKey,
			})
		}
	}
	mcpPuts := make([]kv, 0, len(delta.putMcpSessions))
	for _, rec := range delta.putMcpSessions {
		encoded, err := encodeMcpSession(rec)
		if err != nil {
			return err
		}
		mcpPuts = append(mcpPuts, kv{
			key:   []byte(rec.McpSessionID),
			value: encoded,
		})
	}

	if err := s.db.Update(func(tx *bolt.Tx) error {
		if delta.nextMessageID != nil {
			if err := tx.Bucket(bucketMeta).Put(metaKeyNextMessageID, encodeUint64(uint64(*delta.nextMessageID))); err != nil {
				return err
			}
		}
		sb := tx.Bucket(bucketSessions)
		for _, item := range sessionPuts {
			if err := sb.Put(item.key, item.value); err != nil {
				return err
			}
		}
		for _, id := range delta.deleteSessions {
			if err := sb.Delete([]byte(id.String())); err != nil {
				return err
			}
		}
		secb := tx.Bucket(bucketSessionSecrets)
		for _, item := range secretPuts {
			if err := secb.Put(item.key, item.value); err != nil {
				return err
			}
		}
		for _, id := range delta.deleteSecrets {
			if err := secb.Delete([]byte(id.String())); err != nil {
				return err
			}
		}
		mb := tx.Bucket(bucketMessages)
		fb := tx.Bucket(bucketFederationIndex)
		for _, item := range msgPuts {
			if err := mb.Put(item.key, item.value); err != nil {
				return err
			}
		}
		for _, item := range fedPuts {
			if err := fb.Put(item.key, item.value); err != nil {
				return err
			}
		}
		for _, msg := range delta.deleteMessages {
			if err := mb.Delete(encodeMessageKey(msg.ID)); err != nil {
				return err
			}
			if msg.OriginNode != nil && msg.EnvelopeID != nil {
				if err := fb.Delete(encodeFederationKey(*msg.OriginNode, *msg.EnvelopeID)); err != nil {
					return err
				}
			}
		}
		mcpb := tx.Bucket(bucketMcpSessions)
		for _, item := range mcpPuts {
			if err := mcpb.Put(item.key, item.value); err != nil {
				return err
			}
		}
		for _, id := range delta.deleteMcpSessions {
			if err := mcpb.Delete([]byte(id)); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		return storage.NewIoError(s.path, err)
	}
	return nil
}

// DeleteMessages atomically deletes the specified message IDs from the active store and
// their federation index entries, returning the number of messages removed.
func (s *BboltStore) DeleteMessages(ids []core.MessageId) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if len(ids) == 0 {
		return 0, nil
	}
	next := s.state.Clone()
	deleted := make([]core.MessageRecord, 0, len(ids))
	for _, id := range ids {
		if msg, ok := next.Messages[id]; ok {
			delete(next.Messages, id)
			deleted = append(deleted, msg)
		}
	}
	if len(deleted) == 0 {
		return 0, nil
	}
	if err := s.commitDeltaLocked(txDelta{deleteMessages: deleted}); err != nil {
		return 0, err
	}
	s.state = next
	return len(deleted), nil
}

// ImportState atomically persists a complete BrokerState and StoredMcpSession slice into
// the bbolt store, replacing any existing in-memory snapshot upon commit.
func (s *BboltStore) ImportState(state core.BrokerState, mcpSessions []storage.StoredMcpSession) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	next := state.Clone()
	delta := txDelta{
		putSessions:    make([]sessionWrite, 0, len(next.Sessions)),
		putSecrets:     make(map[core.SessionId]core.SessionSecret, len(next.SessionSecrets)),
		putMessages:    make([]core.MessageRecord, 0, len(next.Messages)),
		putMcpSessions: make([]storage.StoredMcpSession, 0, len(mcpSessions)),
	}
	for id, rec := range next.Sessions {
		_, protected := next.ProtectedSessions[id]
		delta.putSessions = append(delta.putSessions, sessionWrite{record: rec, protected: protected})
	}
	for id, secret := range next.SessionSecrets {
		delta.putSecrets[id] = secret
	}
	var maxID int64
	for _, msg := range next.Messages {
		delta.putMessages = append(delta.putMessages, msg)
		if msg.ID.Int64() > maxID {
			maxID = msg.ID.Int64()
		}
	}
	if maxID+1 > next.NextMessageID {
		next.NextMessageID = maxID + 1
	}
	if next.NextMessageID < 1 {
		next.NextMessageID = 1
	}
	nextID := next.NextMessageID
	delta.nextMessageID = &nextID

	nextMcp := make(map[string]storage.StoredMcpSession, len(mcpSessions))
	for _, rec := range mcpSessions {
		cp := cloneStoredMcpSession(rec)
		nextMcp[cp.McpSessionID] = cp
		delta.putMcpSessions = append(delta.putMcpSessions, cp)
	}

	if err := s.commitDeltaLocked(delta); err != nil {
		return err
	}
	s.state = next
	s.mcpSessions = nextMcp
	return nil
}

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

func (s *BboltStore) ListMessages(q core.MessageHistoryQuery) ([]core.MessageRecord, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return s.state.MessageHistory(q), nil
}

func (s *BboltStore) GetMessage(callerSession core.SessionId, messageID core.MessageId) (core.MessageRecord, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	msg, ok := s.state.Messages[messageID]
	if !ok {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnknownMessage,
			MessageID: messageID,
			Message:   fmt.Sprintf("message %s was not found", messageID),
		})
	}
	if msg.FromSession != callerSession && msg.ToSession != callerSession {
		return core.MessageRecord{}, storage.NewDomainError(&core.DomainError{
			Code:      core.ErrCodeUnauthorizedSession,
			SessionID: callerSession,
			Message:   fmt.Sprintf("unauthorized access to session %q: connection is not bound to this session and session_secret did not match", callerSession),
		})
	}
	return msg.Clone(), nil
}

func (s *BboltStore) SendMessage(input core.SendMessageInput) (storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.SendMessage(input)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	clearSessionExited(&next, input.FromSession, input.Now)

	var delta txDelta
	if !outcome.Deduplicated {
		delta.putMessages = []core.MessageRecord{outcome.Message}
		nextID := next.NextMessageID
		delta.nextMessageID = &nextID
	}
	if rec, ok := next.Sessions[input.FromSession]; ok {
		_, protected := next.ProtectedSessions[input.FromSession]
		delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return storage.StoredMessage{}, err
	}
	s.state = next
	return storage.StoredMessage{
		Message:      outcome.Message,
		Deduplicated: outcome.Deduplicated,
	}, nil
}

func (s *BboltStore) SendMessagesBatch(inputs []core.SendMessageInput) ([]storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.SendMessagesBatch(inputs)
	if err != nil {
		return nil, storage.NewDomainError(err)
	}
	touchedSessions := make(map[core.SessionId]struct{})
	for _, in := range inputs {
		clearSessionExited(&next, in.FromSession, in.Now)
		if _, ok := next.Sessions[in.FromSession]; ok {
			touchedSessions[in.FromSession] = struct{}{}
		}
	}

	var delta txDelta
	for _, item := range outcome.Messages {
		if !item.Deduplicated {
			delta.putMessages = append(delta.putMessages, item.Message)
		}
	}
	if next.NextMessageID != s.state.NextMessageID {
		nextID := next.NextMessageID
		delta.nextMessageID = &nextID
	}
	for id := range touchedSessions {
		_, protected := next.ProtectedSessions[id]
		delta.putSessions = append(delta.putSessions, sessionWrite{
			record:    next.Sessions[id],
			protected: protected,
		})
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return nil, err
	}
	s.state = next

	out := make([]storage.StoredMessage, len(outcome.Messages))
	for i, item := range outcome.Messages {
		out[i] = storage.StoredMessage{
			Message:      item.Message,
			Deduplicated: item.Deduplicated,
		}
	}
	return out, nil
}

func (s *BboltStore) DrainUnread(sessionID core.SessionId, now core.TimestampMs, redelivery core.RedeliveryPolicy) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _ := s.state.DrainUnread(sessionID, now, redelivery)
	clearSessionExited(&next, sessionID, now)

	var delta txDelta
	if len(outcome.Delivered) > 0 {
		delta.putMessages = outcome.Delivered
	}
	if rec, ok := next.Sessions[sessionID]; ok {
		prev, hadPrev := s.state.Sessions[sessionID]
		if !hadPrev || prev.LastSeenAt != rec.LastSeenAt || (prev.ExitedAt != nil) != (rec.ExitedAt != nil) {
			_, protected := next.ProtectedSessions[sessionID]
			delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
		}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return nil, err
	}
	s.state = next
	return outcome.Delivered, nil
}

func (s *BboltStore) DrainMatchingReply(
	toSession, fromSession core.SessionId,
	threadID *string,
	since, now core.TimestampMs,
	redelivery core.RedeliveryPolicy,
) (*core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _ := s.state.DrainMatchingReply(toSession, fromSession, threadID, since, now, redelivery)
	clearSessionExited(&next, toSession, now)

	var delta txDelta
	if outcome.Reply != nil {
		delta.putMessages = []core.MessageRecord{*outcome.Reply}
	}
	if rec, ok := next.Sessions[toSession]; ok {
		prev, hadPrev := s.state.Sessions[toSession]
		if !hadPrev || prev.LastSeenAt != rec.LastSeenAt || (prev.ExitedAt != nil) != (rec.ExitedAt != nil) {
			_, protected := next.ProtectedSessions[toSession]
			delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
		}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return nil, err
	}
	s.state = next
	return outcome.Reply, nil
}

func (s *BboltStore) AckMessage(input core.AckMessageInput) (core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.AckMessage(input)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	clearSessionExited(&next, input.CallerSession, input.Now)

	delta := txDelta{
		putMessages: []core.MessageRecord{outcome.Message},
	}
	if rec, ok := next.Sessions[input.CallerSession]; ok {
		_, protected := next.ProtectedSessions[input.CallerSession]
		delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return core.MessageRecord{}, err
	}
	s.state = next
	return outcome.Message, nil
}

func (s *BboltStore) RevokeMessage(fromSession core.SessionId, messageID core.MessageId, now core.TimestampMs) (core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, outcome, _, err := s.state.RevokeMessage(fromSession, messageID, now)
	if err != nil {
		return core.MessageRecord{}, storage.NewDomainError(err)
	}
	clearSessionExited(&next, fromSession, now)

	delta := txDelta{
		putMessages: []core.MessageRecord{outcome.Message},
	}
	if rec, ok := next.Sessions[fromSession]; ok {
		_, protected := next.ProtectedSessions[fromSession]
		delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return core.MessageRecord{}, err
	}
	s.state = next
	return outcome.Message, nil
}

func (s *BboltStore) Query(q query.Query, ctx query.StorageQueryContext) (query.QueryResponse, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	resp, err := query.Evaluate(s.state, q, ctx)
	if err != nil {
		return query.QueryResponse{}, storage.NewDomainError(err)
	}
	return resp, nil
}

func (s *BboltStore) CallerAwareness(req query.CallerAwarenessRequest) (query.RawCallerAwareness, error) {
	s.mu.RLock()
	defer s.mu.RUnlock()
	return query.EvaluateCallerAwareness(s.state, req), nil
}

func (s *BboltStore) MarkOutboundUnreadSurfaced(fromSession core.SessionId, messageIDs []core.MessageId, now core.TimestampMs) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, marked := query.MarkUnreadSurfaced(s.state, fromSession, messageIDs, now)
	if marked == 0 {
		return 0, nil
	}
	seen := make(map[core.MessageId]struct{}, marked)
	putMessages := make([]core.MessageRecord, 0, marked)
	for _, id := range messageIDs {
		if _, dup := seen[id]; dup {
			continue
		}
		prev, okPrev := s.state.Messages[id]
		cur, okCur := next.Messages[id]
		if okPrev && okCur && prev.UnreadSurfacedAt == nil && cur.UnreadSurfacedAt != nil {
			seen[id] = struct{}{}
			putMessages = append(putMessages, cur)
		}
	}
	if err := s.commitDeltaLocked(txDelta{putMessages: putMessages}); err != nil {
		return 0, err
	}
	s.state = next
	return marked, nil
}

func (s *BboltStore) ClaimResolvedOutboundUnreads(fromSession core.SessionId, now core.TimestampMs) ([]query.ResolvedOutboundSummary, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, resolved := query.ClaimResolvedOutboundUnreads(s.state, fromSession, now)
	if len(resolved) == 0 {
		return resolved, nil
	}
	putMessages := make([]core.MessageRecord, 0, len(resolved))
	for _, item := range resolved {
		if msg, ok := next.Messages[item.MessageID]; ok {
			putMessages = append(putMessages, msg)
		}
	}
	if err := s.commitDeltaLocked(txDelta{putMessages: putMessages}); err != nil {
		return nil, err
	}
	s.state = next
	return resolved, nil
}

func (s *BboltStore) ClaimDueUnreadAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, claimed := claimDueAlertsInState(s.state, alerts.AlertSweepUnreadTimeout, now, limit)
	if len(claimed) == 0 {
		return claimed, nil
	}
	if err := s.commitDeltaLocked(txDelta{putMessages: claimed}); err != nil {
		return nil, err
	}
	s.state = next
	return claimed, nil
}

func (s *BboltStore) ClaimDueAckExpiryAlerts(now core.TimestampMs, limit int) ([]core.MessageRecord, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	next, claimed := claimDueAlertsInState(s.state, alerts.AlertSweepAckExpiry, now, limit)
	if len(claimed) == 0 {
		return claimed, nil
	}
	if err := s.commitDeltaLocked(txDelta{putMessages: claimed}); err != nil {
		return nil, err
	}
	s.state = next
	return claimed, nil
}

func (s *BboltStore) ClaimAndEnqueueDueAlerts(kind alerts.AlertSweepKind, ctx storage.AlertSweepContext) (alerts.AlertSweepOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if ctx.Limit <= 0 {
		return alerts.AlertSweepOutcome{}, nil
	}
	cur, claimed := claimDueAlertsInState(s.state, kind, ctx.Now, ctx.Limit)
	if len(claimed) == 0 {
		return alerts.AlertSweepOutcome{}, nil
	}

	touchedMsgIDs := make(map[core.MessageId]struct{}, len(claimed)*2)
	for _, msg := range claimed {
		touchedMsgIDs[msg.ID] = struct{}{}
	}

	outcome := alerts.AlertSweepOutcome{
		ClaimedCount: len(claimed),
		Enqueued:     make([]core.MessageRecord, 0, len(claimed)),
	}
	for _, original := range claimed {
		var senderPtr *core.SessionRecord
		if rec, ok := cur.Sessions[original.FromSession]; ok {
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

		recipientRec, hasRecipient := cur.Sessions[original.ToSession]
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
			return alerts.AlertSweepOutcome{}, storage.NewDomainError(err)
		}
		nextState, sent, _, err := cur.SendMessage(alertInput)
		if err != nil {
			return alerts.AlertSweepOutcome{}, storage.NewDomainError(err)
		}
		cur = nextState
		touchedMsgIDs[sent.Message.ID] = struct{}{}
		if kind == alerts.AlertSweepUnreadTimeout {
			if msg, ok := cur.Messages[original.ID]; ok &&
				msg.FromSession == original.FromSession &&
				(msg.Status.IsPending() || msg.Status.IsQueuedForPeer()) &&
				msg.UnreadSurfacedAt == nil {
				ts := ctx.Now
				updated := msg.Clone()
				updated.UnreadSurfacedAt = &ts
				cur.Messages[original.ID] = updated
				touchedMsgIDs[original.ID] = struct{}{}
			}
		}
		outcome.Enqueued = append(outcome.Enqueued, sent.Message)
	}

	var delta txDelta
	delta.putMessages = make([]core.MessageRecord, 0, len(touchedMsgIDs))
	for id := range touchedMsgIDs {
		if msg, ok := cur.Messages[id]; ok {
			delta.putMessages = append(delta.putMessages, msg)
		}
	}
	if cur.NextMessageID != s.state.NextMessageID {
		nextID := cur.NextMessageID
		delta.nextMessageID = &nextID
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return alerts.AlertSweepOutcome{}, err
	}
	s.state = cur
	return outcome, nil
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

func (s *BboltStore) RecordFederatedOutbound(input storage.RecordFederatedOutboundInput) (storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	body, err := core.ParseMessageBody(input.Body)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	if err := core.ValidateMessageMetadata(input.Metadata); err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	threadID := core.NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := core.ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}

	if input.IdempotencyKey != nil {
		for _, existing := range sortedStateMessages(s.state) {
			if existing.FromSession == input.FromSession &&
				existing.IdempotencyKey != nil &&
				*existing.IdempotencyKey == *input.IdempotencyKey {
				if existing.MatchesIdempotentSend(input.ToSession, body, threadID, input.RequireAck, ackTimeout) {
					next := s.state.Clone()
					clearSessionExited(&next, input.FromSession, input.Now)
					var delta txDelta
					if rec, ok := next.Sessions[input.FromSession]; ok {
						_, protected := next.ProtectedSessions[input.FromSession]
						delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
					}
					if err := s.commitDeltaLocked(delta); err != nil {
						return storage.StoredMessage{}, err
					}
					s.state = next
					return storage.StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
				}
				return storage.StoredMessage{}, storage.NewDomainError(&core.DomainError{
					Code:      core.ErrCodeIdempotencyConflict,
					MessageID: existing.ID,
					Message:   fmt.Sprintf("idempotency_key %q was already used for message %s with a different recipient, thread, or body", *input.IdempotencyKey, existing.ID),
				})
			}
		}
	}

	if existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID); found {
		return storage.StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
	}

	next := s.state.Clone()
	nextIDVal := max(next.NextMessageID, 1)
	id, err := core.NewMessageId(nextIDVal)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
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
		Metadata:          cloneStringMap(input.Metadata),
		Status:            core.QueuedForPeerStatus(),
		CreatedAt:         input.Now,
		AckState:          core.AckStateUnacked,
		RequireAck:        input.RequireAck,
		AckTimeoutSeconds: ackTimeout,
		UnreadAlertAt:     unreadAlertCopy,
		OriginNode:        &originNode,
		EnvelopeID:        &envelopeID,
	}
	next.Messages[id] = msg.Clone()
	next.NextMessageID = id.Int64() + 1
	clearSessionExited(&next, input.FromSession, input.Now)

	nextID := next.NextMessageID
	delta := txDelta{
		putMessages:   []core.MessageRecord{msg},
		nextMessageID: &nextID,
	}
	if rec, ok := next.Sessions[input.FromSession]; ok {
		_, protected := next.ProtectedSessions[input.FromSession]
		delta.putSessions = []sessionWrite{{record: rec, protected: protected}}
	}
	if err := s.commitDeltaLocked(delta); err != nil {
		return storage.StoredMessage{}, err
	}
	s.state = next
	return storage.StoredMessage{Message: msg, Deduplicated: false}, nil
}

func (s *BboltStore) PromoteFederatedOutboundToPending(originNode core.NodeId, envelopeID core.EnvelopeId) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, found := findMessageByOriginEnvelope(s.state, originNode, envelopeID)
	if !found {
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if !existing.Status.IsQueuedForPeer() {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	nextStatus, ok := existing.Status.ConfirmPeerIngest()
	if !ok {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = nextStatus
	updated.AckDeadlineAtMs = nil
	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	if err := s.commitDeltaLocked(txDelta{putMessages: []core.MessageRecord{updated}}); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	s.state = next
	return storage.FederatedStateOutcome{Status: storage.FederatedStateApplied, Message: &updated}, nil
}

func (s *BboltStore) IngestFederatedMessage(input storage.IngestFederatedMessageInput) (storage.StoredMessage, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	body, err := core.ParseMessageBody(input.Body)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	if err := core.ValidateMessageMetadata(input.Metadata); err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}
	threadID := core.NormalizeOptionalText(input.ThreadID)
	ackTimeout, err := core.ValidateSendAckLease(input.RequireAck, input.AckTimeoutSeconds)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
	}

	if existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID); found {
		return storage.StoredMessage{Message: existing.Clone(), Deduplicated: true}, nil
	}

	if _, ok := s.state.Sessions[input.ToSession]; !ok {
		return storage.StoredMessage{}, storage.NewDomainError(&core.DomainError{
			Code:    core.ErrCodeUnknownTargetSession,
			Message: fmt.Sprintf("target session %q is not registered; call `list_sessions` to see active peers", input.ToSession),
		})
	}

	next := s.state.Clone()
	nextIDVal := max(next.NextMessageID, 1)
	id, err := core.NewMessageId(nextIDVal)
	if err != nil {
		return storage.StoredMessage{}, storage.NewDomainError(err)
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
		Metadata:          cloneStringMap(input.Metadata),
		Status:            core.PendingStatus(),
		CreatedAt:         input.Now,
		AckState:          core.AckStateUnacked,
		RequireAck:        input.RequireAck,
		AckTimeoutSeconds: ackTimeout,
		OriginNode:        &originNode,
		OriginMessageID:   originMsgID,
		EnvelopeID:        &envelopeID,
	}
	next.Messages[id] = msg.Clone()
	next.NextMessageID = id.Int64() + 1

	nextID := next.NextMessageID
	if err := s.commitDeltaLocked(txDelta{
		putMessages:   []core.MessageRecord{msg},
		nextMessageID: &nextID,
	}); err != nil {
		return storage.StoredMessage{}, err
	}
	s.state = next
	return storage.StoredMessage{Message: msg, Deduplicated: false}, nil
}

func (s *BboltStore) ApplyFederatedDeliveryReceipt(input storage.ApplyFederatedDeliveryReceiptInput) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if existing.Status.IsDelivered() {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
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
	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	if err := s.commitDeltaLocked(txDelta{putMessages: []core.MessageRecord{updated}}); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	s.state = next
	return storage.FederatedStateOutcome{Status: storage.FederatedStateApplied, Message: &updated}, nil
}

func (s *BboltStore) ApplyFederatedAck(input storage.ApplyFederatedAckInput) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	ackNote, err := core.ValidateAckNote(input.AckNote)
	if err != nil {
		return storage.FederatedStateOutcome{}, storage.NewDomainError(err)
	}
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}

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
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}

	if !advancedDelivery && existing.AckState == nextAckState {
		staleTimestamp := existing.AckUpdatedAtMs != nil && input.UpdatedAt.Int64() < existing.AckUpdatedAtMs.Int64()
		exactDuplicate := existing.AckUpdatedAtMs != nil &&
			existing.AckUpdatedAtMs.Int64() == input.UpdatedAt.Int64() &&
			stringPtrEqual(existing.AckNote, ackNote)
		if staleTimestamp || exactDuplicate {
			cp := existing.Clone()
			return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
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

	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	if err := s.commitDeltaLocked(txDelta{putMessages: []core.MessageRecord{updated}}); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	s.state = next
	return storage.FederatedStateOutcome{Status: storage.FederatedStateApplied, Message: &updated}, nil
}

func (s *BboltStore) ApplyFederatedRevoke(input storage.ApplyFederatedRevokeInput) (storage.FederatedStateOutcome, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	existing, found := findMessageByOriginEnvelope(s.state, input.OriginNode, input.EnvelopeID)
	if !found {
		return storage.FederatedStateOutcome{Status: storage.FederatedStateNotFound}, nil
	}
	if existing.Status.IsRevoked() || existing.Status.IsDelivered() {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	revokedStatus, ok := existing.Status.Revoke(input.RevokedAt)
	if !ok {
		cp := existing.Clone()
		return storage.FederatedStateOutcome{Status: storage.FederatedStateAlreadyApplied, Message: &cp}, nil
	}
	updated := existing.Clone()
	updated.Status = revokedStatus
	updated.AckDeadlineAtMs = nil
	updated.AckExpired = false
	next := s.state.Clone()
	next.Messages[updated.ID] = updated.Clone()
	if err := s.commitDeltaLocked(txDelta{putMessages: []core.MessageRecord{updated}}); err != nil {
		return storage.FederatedStateOutcome{}, err
	}
	s.state = next
	return storage.FederatedStateOutcome{Status: storage.FederatedStateApplied, Message: &updated}, nil
}

func claimDueAlertsInState(
	state core.BrokerState,
	kind alerts.AlertSweepKind,
	now core.TimestampMs,
	limit int,
) (core.BrokerState, []core.MessageRecord) {
	if limit <= 0 {
		return state.Clone(), []core.MessageRecord{}
	}
	candidates := make([]core.MessageRecord, 0)
	for _, msg := range state.Messages {
		switch kind {
		case alerts.AlertSweepUnreadTimeout:
			if (msg.Status.IsPending() || msg.Status.IsQueuedForPeer()) &&
				msg.UnreadAlertAt != nil &&
				msg.UnreadAlertAt.Int64() <= now.Int64() &&
				msg.UnreadAlertSentAt == nil {
				candidates = append(candidates, msg)
			}
		case alerts.AlertSweepAckExpiry:
			if msg.Status.IsDelivered() &&
				msg.RequireAck &&
				msg.AckState == core.AckStateStarted &&
				msg.AckDeadlineAtMs != nil &&
				msg.AckDeadlineAtMs.Int64() <= now.Int64() &&
				msg.AckExpiryAlertSentAt == nil {
				candidates = append(candidates, msg)
			}
		}
	}

	slices.SortFunc(candidates, func(a, b core.MessageRecord) int {
		var ta, tb int64
		if kind == alerts.AlertSweepUnreadTimeout {
			ta, tb = a.UnreadAlertAt.Int64(), b.UnreadAlertAt.Int64()
		} else {
			ta, tb = a.AckDeadlineAtMs.Int64(), b.AckDeadlineAtMs.Int64()
		}
		if ta < tb {
			return -1
		}
		if ta > tb {
			return 1
		}
		if a.ID.Int64() < b.ID.Int64() {
			return -1
		}
		if a.ID.Int64() > b.ID.Int64() {
			return 1
		}
		return 0
	})
	if len(candidates) > limit {
		candidates = candidates[:limit]
	}

	next := state.Clone()
	claimed := make([]core.MessageRecord, 0, len(candidates))
	for _, msg := range candidates {
		updated := msg.Clone()
		ts := now
		if kind == alerts.AlertSweepUnreadTimeout {
			updated.UnreadAlertSentAt = &ts
		} else {
			updated.AckExpiryAlertSentAt = &ts
		}
		next.Messages[updated.ID] = updated.Clone()
		claimed = append(claimed, updated)
	}
	return next, claimed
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

func sortedStateMessages(state core.BrokerState) []core.MessageRecord {
	out := make([]core.MessageRecord, 0, len(state.Messages))
	for _, msg := range state.Messages {
		out = append(out, msg)
	}
	slices.SortFunc(out, func(a, b core.MessageRecord) int {
		if a.ID.Int64() < b.ID.Int64() {
			return -1
		}
		if a.ID.Int64() > b.ID.Int64() {
			return 1
		}
		return 0
	})
	return out
}

func findMessageByOriginEnvelope(state core.BrokerState, originNode core.NodeId, envelopeID core.EnvelopeId) (core.MessageRecord, bool) {
	for _, msg := range sortedStateMessages(state) {
		if msg.OriginNode != nil && *msg.OriginNode == originNode &&
			msg.EnvelopeID != nil && *msg.EnvelopeID == envelopeID {
			return msg, true
		}
	}
	return core.MessageRecord{}, false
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

func stringPtrEqual(a, b *string) bool {
	if a == nil && b == nil {
		return true
	}
	if a == nil || b == nil {
		return false
	}
	return *a == *b
}

func cloneBoltOptions(opts *bolt.Options) *bolt.Options {
	if opts == nil {
		return &bolt.Options{Timeout: defaultOpenTimeout}
	}
	cp := *opts
	if cp.Timeout == 0 {
		cp.Timeout = defaultOpenTimeout
	}
	return &cp
}

func ensureOwnerOnlyDir(dir string) error {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	if runtime.GOOS == "windows" {
		return nil
	}
	return os.Chmod(dir, 0o700)
}

func restrictFilePermissions(path string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	if err := os.Chmod(path, 0o600); err != nil {
		return storage.NewIoError(path, err)
	}
	return nil
}
