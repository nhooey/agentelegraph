// Package tiered composes an active BrokerStore with manifest-pruned monthly
// archive partitions to provide transparent read merging and terminal immutability.
package tiered

import (
	"errors"
	"os"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/storage/archive"
)

// ReaderOption configures an ArchiveReader.
type ReaderOption func(*ArchiveReader)

// WithOnPartitionOpen registers a hook invoked right before opening a monthly
// .ndjson.zst partition file for streaming. Useful in tests to verify that
// manifest pruning never opens unrelated monthly partitions.
func WithOnPartitionOpen(fn func(month string)) ReaderOption {
	return func(r *ArchiveReader) {
		r.onPartitionOpen = fn
	}
}

// ArchiveReader streams sealed messages from monthly .ndjson.zst archive partitions
// using YYYY-MM.meta.json manifests for O(1) partition pruning and degrading cleanly
// when the archive directory or individual partition files do not exist.
type ArchiveReader struct {
	dir             string
	onPartitionOpen func(month string)
}

// NewArchiveReader constructs a manifest-pruned ArchiveReader for dir.
func NewArchiveReader(dir string, opts ...ReaderOption) *ArchiveReader {
	r := &ArchiveReader{dir: dir}
	for _, opt := range opts {
		if opt != nil {
			opt(r)
		}
	}
	return r
}

// Dir returns the archive directory path scanned by this reader.
func (r *ArchiveReader) Dir() string {
	if r == nil {
		return ""
	}
	return r.dir
}

// ListPartitions returns manifests for all monthly partitions in r.Dir(), sorted
// chronologically by month ascending. Missing directories return an empty slice
// and nil error.
func (r *ArchiveReader) ListPartitions() ([]archive.PartitionManifest, error) {
	if r == nil || strings.TrimSpace(r.dir) == "" {
		return []archive.PartitionManifest{}, nil
	}
	return archive.ListPartitions(r.dir)
}

// ManifestMatchesBounds reports whether a partition described by manifest can
// possibly contain any message satisfying bounds.
func ManifestMatchesBounds(manifest archive.PartitionManifest, bounds query.ArchiveScanBounds) bool {
	if manifest.MessageCount == 0 || bounds.IsEmpty() {
		return false
	}
	if bounds.MessageID != nil {
		if *bounds.MessageID < manifest.MinID || *bounds.MessageID > manifest.MaxID {
			return false
		}
	}
	if bounds.SinceID != nil && manifest.MaxID <= *bounds.SinceID {
		return false
	}
	if bounds.MinCreatedAtMs != nil && manifest.MaxCreatedAtMs < *bounds.MinCreatedAtMs {
		return false
	}
	if bounds.MaxCreatedAtMs != nil && manifest.MinCreatedAtMs > *bounds.MaxCreatedAtMs {
		return false
	}
	return true
}

// RecordMatchesBounds reports whether rec satisfies bounds.
func RecordMatchesBounds(rec archive.ArchivedMessage, bounds query.ArchiveScanBounds) bool {
	if bounds.MessageID != nil && rec.MessageID != *bounds.MessageID {
		return false
	}
	if bounds.SinceID != nil && rec.MessageID <= *bounds.SinceID {
		return false
	}
	if bounds.MinCreatedAtMs != nil && rec.CreatedAtMs < *bounds.MinCreatedAtMs {
		return false
	}
	if bounds.MaxCreatedAtMs != nil && rec.CreatedAtMs > *bounds.MaxCreatedAtMs {
		return false
	}
	return true
}

// Scan streams archived messages matching bounds across manifest-pruned partitions
// in chronological partition order. Returning archive.ErrStopIteration from fn stops
// scanning cleanly with a nil error. Missing archive directories or partition files
// deleted concurrently (os.ErrNotExist) produce zero errors.
func (r *ArchiveReader) Scan(bounds query.ArchiveScanBounds, fn func(core.MessageRecord) error) error {
	if r == nil || strings.TrimSpace(r.dir) == "" || bounds.IsEmpty() {
		return nil
	}
	manifests, err := archive.ListPartitions(r.dir)
	if err != nil {
		return err
	}

	for _, manifest := range manifests {
		if !ManifestMatchesBounds(manifest, bounds) {
			continue
		}
		if r.onPartitionOpen != nil {
			r.onPartitionOpen(manifest.Month)
		}

		stopAll := false
		readErr := archive.ReadPartition(r.dir, manifest.Month, func(rec archive.ArchivedMessage) error {
			// Records within each monthly partition are sealed in ascending MessageID order.
			if bounds.MessageID != nil && rec.MessageID > *bounds.MessageID {
				return archive.ErrStopIteration
			}
			if !RecordMatchesBounds(rec, bounds) {
				return nil
			}
			msg, convErr := rec.ToMessageRecord()
			if convErr != nil {
				return convErr
			}
			if cbErr := fn(msg); cbErr != nil {
				if errors.Is(cbErr, archive.ErrStopIteration) {
					stopAll = true
					return archive.ErrStopIteration
				}
				return cbErr
			}
			if bounds.MessageID != nil {
				stopAll = true
				return archive.ErrStopIteration
			}
			return nil
		})
		if readErr != nil {
			if errors.Is(readErr, os.ErrNotExist) {
				// Partition was deleted concurrently between ListPartitions and ReadPartition.
				continue
			}
			return readErr
		}
		if stopAll {
			return nil
		}
	}
	return nil
}

// GetMessage performs a manifest-pruned point lookup for messageID across monthly
// archive partitions. Returns (msg, true, nil) when found, (zero, false, nil) when
// absent or when archive files/directories do not exist.
func (r *ArchiveReader) GetMessage(messageID core.MessageId) (core.MessageRecord, bool, error) {
	id := messageID.Int64()
	bounds := query.ArchiveScanBounds{MessageID: &id}
	var found core.MessageRecord
	ok := false
	err := r.Scan(bounds, func(msg core.MessageRecord) error {
		found = msg
		ok = true
		return archive.ErrStopIteration
	})
	if err != nil {
		return core.MessageRecord{}, false, err
	}
	return found, ok, nil
}

// ReadMessages collects all archived messages matching bounds.
func (r *ArchiveReader) ReadMessages(bounds query.ArchiveScanBounds) ([]core.MessageRecord, error) {
	var out []core.MessageRecord
	if err := r.Scan(bounds, func(msg core.MessageRecord) error {
		out = append(out, msg)
		return nil
	}); err != nil {
		return nil, err
	}
	return out, nil
}
