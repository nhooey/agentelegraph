package bbolt

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	bolt "go.etcd.io/bbolt"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const defaultOpenTimeout = 5 * time.Second

// BboltStore is a pure-Go bbolt implementation of storage.BrokerStore that embeds
// *storage.StateEngine for shared domain planning and synchronized reads while
// committing targeted deltas atomically via bbolt.DB.Update transactions and serving
// O(1) federation lookups from bucketFederationIndex.
type BboltStore struct {
	*storage.StateEngine
	path         string
	opts         *bolt.Options
	db           *bolt.DB
	beforeCommit func(storage.StateDelta) error
}

var _ storage.BrokerStore = (*BboltStore)(nil)

// Open opens or creates a bbolt active store at path with 0o700 parent directory and 0o600
// database file permissions, initializes required buckets, validates format_version,
// reconciles bucketFederationIndex against persisted messages, and hydrates active state.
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
		path: path,
		opts: effectiveOpts,
		db:   db,
	}
	store.StateEngine = storage.NewStateEngine(storage.StateEngineHooks{
		CommitDelta:      store.commitDeltaLocked,
		LookupFederation: store.lookupMessageByOriginEnvelopeLocked,
	})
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
	return s.WithLock(func(core.BrokerState) error {
		if s.db == nil {
			return nil
		}
		err := s.db.Close()
		s.db = nil
		if err != nil {
			return storage.NewIoError(s.path, err)
		}
		return nil
	})
}

// WithProtectedSessions configures session IDs (such as static identities) that PruneExpired
// must never delete.
func (s *BboltStore) WithProtectedSessions(sessions map[core.SessionId]struct{}) *BboltStore {
	s.AddProtectedSessions(sessions)
	return s
}

// FileSize returns the current on-disk size in bytes of the bbolt database file.
func (s *BboltStore) FileSize() (int64, error) {
	var size int64
	if err := s.WithRLock(func(core.BrokerState) error {
		info, err := os.Stat(s.path)
		if err != nil {
			return storage.NewIoError(s.path, err)
		}
		size = info.Size()
		return nil
	}); err != nil {
		return 0, err
	}
	return size, nil
}

// HealthCheck verifies the bbolt database is open and readable.
func (s *BboltStore) HealthCheck() error {
	return s.WithRLock(func(core.BrokerState) error {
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
	})
}

type kvPair struct {
	key   []byte
	value []byte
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
	expectedFedIndex := make(map[string][]byte)
	var repairFedPuts []kvPair
	var staleFedDeletes [][]byte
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
			if msg.OriginNode != nil && msg.EnvelopeID != nil {
				fedKey := string(encodeFederationKey(*msg.OriginNode, *msg.EnvelopeID))
				if _, exists := expectedFedIndex[fedKey]; !exists {
					expectedFedIndex[fedKey] = encodeMessageKey(msg.ID)
				}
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

		seenFed := make(map[string]struct{}, len(expectedFedIndex))
		if err := tx.Bucket(bucketFederationIndex).ForEach(func(k, v []byte) error {
			kStr := string(k)
			wantVal, exists := expectedFedIndex[kStr]
			if !exists {
				staleFedDeletes = append(staleFedDeletes, bytes.Clone(k))
				return nil
			}
			seenFed[kStr] = struct{}{}
			if !bytes.Equal(v, wantVal) {
				repairFedPuts = append(repairFedPuts, kvPair{
					key:   bytes.Clone(k),
					value: wantVal,
				})
			}
			return nil
		}); err != nil {
			return err
		}
		for kStr, wantVal := range expectedFedIndex {
			if _, ok := seenFed[kStr]; !ok {
				repairFedPuts = append(repairFedPuts, kvPair{
					key:   []byte(kStr),
					value: wantVal,
				})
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

	if len(repairFedPuts) > 0 || len(staleFedDeletes) > 0 {
		if err := s.db.Update(func(tx *bolt.Tx) error {
			fb := tx.Bucket(bucketFederationIndex)
			for _, item := range repairFedPuts {
				if err := fb.Put(item.key, item.value); err != nil {
					return err
				}
			}
			for _, key := range staleFedDeletes {
				if err := fb.Delete(key); err != nil {
					return err
				}
			}
			return nil
		}); err != nil {
			return storage.NewIoError(s.path, err)
		}
	}

	if maxMsgID+1 > hydrated.NextMessageID {
		hydrated.NextMessageID = maxMsgID + 1
	}
	s.ResetFromHydrated(hydrated, mcpSessions)
	return nil
}

func (s *BboltStore) commitDeltaLocked(delta storage.StateDelta) error {
	if s.db == nil {
		return storage.NewIoError(s.path, errors.New("bbolt store is closed"))
	}
	if delta.IsEmpty() {
		return nil
	}

	sessionPuts := make([]kvPair, 0, len(delta.PutSessions))
	for _, sw := range delta.PutSessions {
		encoded, err := encodeSessionRecord(sw.Record, sw.Protected)
		if err != nil {
			return err
		}
		sessionPuts = append(sessionPuts, kvPair{
			key:   []byte(sw.Record.SessionID.String()),
			value: encoded,
		})
	}
	secretPuts := make([]kvPair, 0, len(delta.PutSecrets))
	for id, secret := range delta.PutSecrets {
		encoded, err := encodeSessionSecret(secret)
		if err != nil {
			return err
		}
		secretPuts = append(secretPuts, kvPair{
			key:   []byte(id.String()),
			value: encoded,
		})
	}
	msgPuts := make([]kvPair, 0, len(delta.PutMessages))
	fedPuts := make([]kvPair, 0)
	for _, msg := range delta.PutMessages {
		encoded, err := encodeMessageRecord(msg)
		if err != nil {
			return err
		}
		msgKey := encodeMessageKey(msg.ID)
		msgPuts = append(msgPuts, kvPair{key: msgKey, value: encoded})
		if msg.OriginNode != nil && msg.EnvelopeID != nil {
			fedPuts = append(fedPuts, kvPair{
				key:   encodeFederationKey(*msg.OriginNode, *msg.EnvelopeID),
				value: msgKey,
			})
		}
	}
	mcpPuts := make([]kvPair, 0, len(delta.PutMcpSessions))
	for _, rec := range delta.PutMcpSessions {
		encoded, err := encodeMcpSession(rec)
		if err != nil {
			return err
		}
		mcpPuts = append(mcpPuts, kvPair{
			key:   []byte(rec.McpSessionID),
			value: encoded,
		})
	}

	if err := s.db.Update(func(tx *bolt.Tx) error {
		if delta.NextMessageID != nil {
			if err := tx.Bucket(bucketMeta).Put(metaKeyNextMessageID, encodeUint64(uint64(*delta.NextMessageID))); err != nil {
				return err
			}
		}
		sb := tx.Bucket(bucketSessions)
		for _, item := range sessionPuts {
			if err := sb.Put(item.key, item.value); err != nil {
				return err
			}
		}
		for _, id := range delta.DeleteSessions {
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
		for _, id := range delta.DeleteSecrets {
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
		for _, msg := range delta.DeleteMessages {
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
		for _, id := range delta.DeleteMcpSessions {
			if err := mcpb.Delete([]byte(id)); err != nil {
				return err
			}
		}
		if s.beforeCommit != nil {
			if err := s.beforeCommit(delta); err != nil {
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
	var count int
	if err := s.WithLock(func(core.BrokerState) error {
		n, delta := s.PlanDeleteMessagesLocked(ids)
		if n == 0 {
			return nil
		}
		if err := s.CommitDeltaLocked(delta); err != nil {
			return err
		}
		count = n
		return nil
	}); err != nil {
		return 0, err
	}
	return count, nil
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
