package bbolt

import (
	"errors"

	bolt "go.etcd.io/bbolt"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

func (s *BboltStore) lookupFederationIndexOnDiskLocked(
	originNode core.NodeId,
	envelopeID core.EnvelopeId,
) (core.MessageId, bool, error) {
	if s.db == nil {
		return core.MessageId{}, false, storage.NewIoError(s.path, errors.New("bbolt store is closed"))
	}
	fedKey := encodeFederationKey(originNode, envelopeID)
	var msgID core.MessageId
	var found bool
	if err := s.db.View(func(tx *bolt.Tx) error {
		fb := tx.Bucket(bucketFederationIndex)
		if fb == nil {
			return nil
		}
		rawID := fb.Get(fedKey)
		if rawID == nil {
			return nil
		}
		decoded, err := decodeMessageKey(rawID)
		if err != nil {
			return nil
		}
		msgID = decoded
		found = true
		return nil
	}); err != nil {
		return core.MessageId{}, false, storage.NewIoError(s.path, err)
	}
	return msgID, found, nil
}

// lookupMessageByOriginEnvelopeLocked performs an O(1) point lookup in bucketFederationIndex
// and verifies the referenced message in the synchronized state snapshot, falling back safely
// to the in-memory index if an existing v1 database lacks an on-disk index entry.
func (s *BboltStore) lookupMessageByOriginEnvelopeLocked(
	originNode core.NodeId,
	envelopeID core.EnvelopeId,
) (core.MessageRecord, bool, error) {
	msgID, found, err := s.lookupFederationIndexOnDiskLocked(originNode, envelopeID)
	if err != nil {
		return core.MessageRecord{}, false, err
	}
	if found {
		if msg, ok := s.LookupMessageByIDLocked(msgID); ok &&
			msg.OriginNode != nil && *msg.OriginNode == originNode &&
			msg.EnvelopeID != nil && *msg.EnvelopeID == envelopeID {
			return msg, true, nil
		}
	}
	if msg, ok := s.LookupByOriginEnvelopeLocked(originNode, envelopeID); ok {
		return msg, true, nil
	}
	return core.MessageRecord{}, false, nil
}
