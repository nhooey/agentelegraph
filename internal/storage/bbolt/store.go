package bbolt

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"

	bolt "go.etcd.io/bbolt"

	"github.com/nhooey/agentelegraph/internal/core"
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
