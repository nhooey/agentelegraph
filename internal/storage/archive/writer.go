package archive

import (
	"bufio"
	"bytes"
	"cmp"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"slices"
	"sync"

	"github.com/klauspost/compress/zstd"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/storage"
)

// ErrStopIteration may be returned from a ReadPartition callback to stop streaming early
// without reporting an error.
var ErrStopIteration = errors.New("stop partition iteration")

// Writer seals terminal broker messages into monthly zstd-compressed NDJSON partitions
// with companion YYYY-MM.meta.json sidecar manifests.
type Writer struct {
	mu    sync.Mutex
	dir   string
	level zstd.EncoderLevel
}

// NewWriter constructs an archive Writer targeting dir.
func NewWriter(dir string) *Writer {
	return &Writer{
		dir:   dir,
		level: zstd.SpeedDefault,
	}
}

// Dir returns the archive directory path managed by this Writer.
func (w *Writer) Dir() string {
	return w.dir
}

// SealMessages groups messages by UTC creation month (YYYY-MM), merges them deduplicated
// by MessageId (ID ASC) with any existing monthly partitions, fsyncs both the compressed
// partition and manifest temp files, and atomically renames them into place.
func (w *Writer) SealMessages(messages []core.MessageRecord) ([]PartitionManifest, error) {
	if len(messages) == 0 {
		return nil, nil
	}
	w.mu.Lock()
	defer w.mu.Unlock()
	if err := ensureOwnerOnlyDir(w.dir); err != nil {
		return nil, storage.NewIoError(w.dir, err)
	}

	grouped := make(map[string][]core.MessageRecord)
	for _, msg := range messages {
		month := MonthForTimestamp(msg.CreatedAt)
		grouped[month] = append(grouped[month], msg)
	}

	months := make([]string, 0, len(grouped))
	for month := range grouped {
		months = append(months, month)
	}
	slices.Sort(months)

	manifests := make([]PartitionManifest, 0, len(months))
	for _, month := range months {
		manifest, err := w.sealMonth(month, grouped[month])
		if err != nil {
			return nil, err
		}
		manifests = append(manifests, manifest)
	}
	return manifests, nil
}

func (w *Writer) sealMonth(month string, incoming []core.MessageRecord) (PartitionManifest, error) {
	archivedIncoming := make([]ArchivedMessage, 0, len(incoming))
	for _, msg := range incoming {
		rec, err := NewArchivedMessage(msg)
		if err != nil {
			return PartitionManifest{}, err
		}
		archivedIncoming = append(archivedIncoming, rec)
	}
	slices.SortFunc(archivedIncoming, func(a, b ArchivedMessage) int {
		return cmp.Compare(a.MessageID, b.MessageID)
	})
	archivedIncoming = deduplicateSorted(archivedIncoming)

	partPath := PartitionPath(w.dir, month)
	metaPath := ManifestPath(w.dir, month)

	tmpFile, err := os.CreateTemp(w.dir, "."+month+PartitionFileExt+".*.tmp")
	if err != nil {
		return PartitionManifest{}, storage.NewIoError(w.dir, err)
	}
	partTmpPath := tmpFile.Name()
	var metaTmpPath string
	cleanupPartTmp := true
	cleanupMetaTmp := false
	defer func() {
		if cleanupPartTmp && partTmpPath != "" {
			_ = os.Remove(partTmpPath)
		}
		if cleanupMetaTmp && metaTmpPath != "" {
			_ = os.Remove(metaTmpPath)
		}
	}()

	if err := restrictFilePermissions(partTmpPath); err != nil {
		_ = tmpFile.Close()
		return PartitionManifest{}, storage.NewIoError(partTmpPath, err)
	}

	hasher := sha256.New()
	var compressedCounter countingWriter
	mw := io.MultiWriter(tmpFile, hasher, &compressedCounter)

	zw, err := zstd.NewWriter(mw, zstd.WithEncoderLevel(w.level))
	if err != nil {
		_ = tmpFile.Close()
		return PartitionManifest{}, storage.NewIoError(partTmpPath, fmt.Errorf("create zstd writer: %w", err))
	}

	manifest := PartitionManifest{Month: month}
	var uncompressedBytes int64
	var lastWrittenID int64
	hasWritten := false

	writeRecord := func(rec ArchivedMessage) error {
		if hasWritten && rec.MessageID == lastWrittenID {
			return nil
		}
		line, err := rec.MarshalNDJSON()
		if err != nil {
			return err
		}
		if _, err := zw.Write(line); err != nil {
			return storage.NewIoError(partTmpPath, err)
		}
		if _, err := zw.Write([]byte{'\n'}); err != nil {
			return storage.NewIoError(partTmpPath, err)
		}
		uncompressedBytes += int64(len(line) + 1)
		manifest.observeRecord(rec)
		lastWrittenID = rec.MessageID
		hasWritten = true
		return nil
	}

	incomingIdx := 0
	mergeErr := ReadPartition(w.dir, month, func(existing ArchivedMessage) error {
		for incomingIdx < len(archivedIncoming) && archivedIncoming[incomingIdx].MessageID < existing.MessageID {
			if err := writeRecord(archivedIncoming[incomingIdx]); err != nil {
				return err
			}
			incomingIdx++
		}
		if incomingIdx < len(archivedIncoming) && archivedIncoming[incomingIdx].MessageID == existing.MessageID {
			rec := archivedIncoming[incomingIdx]
			incomingIdx++
			return writeRecord(rec)
		}
		return writeRecord(existing)
	})
	if mergeErr != nil && !errors.Is(mergeErr, os.ErrNotExist) {
		_ = zw.Close()
		_ = tmpFile.Close()
		return PartitionManifest{}, mergeErr
	}

	for incomingIdx < len(archivedIncoming) {
		if err := writeRecord(archivedIncoming[incomingIdx]); err != nil {
			_ = zw.Close()
			_ = tmpFile.Close()
			return PartitionManifest{}, err
		}
		incomingIdx++
	}

	if err := zw.Close(); err != nil {
		_ = tmpFile.Close()
		return PartitionManifest{}, storage.NewIoError(partTmpPath, err)
	}
	if err := tmpFile.Sync(); err != nil {
		_ = tmpFile.Close()
		return PartitionManifest{}, storage.NewIoError(partTmpPath, err)
	}
	if err := tmpFile.Close(); err != nil {
		return PartitionManifest{}, storage.NewIoError(partTmpPath, err)
	}

	manifest.CompressedBytes = compressedCounter.n
	manifest.UncompressedBytes = uncompressedBytes
	manifest.SHA256 = hex.EncodeToString(hasher.Sum(nil))

	metaRaw, err := marshalManifest(manifest)
	if err != nil {
		return PartitionManifest{}, err
	}
	metaTmpPath, err = writeTempFileAndSync(w.dir, "."+month+ManifestFileExt+".*.tmp", metaRaw)
	if err != nil {
		return PartitionManifest{}, err
	}
	cleanupMetaTmp = true

	if err := os.Rename(partTmpPath, partPath); err != nil {
		return PartitionManifest{}, storage.NewIoError(partPath, err)
	}
	cleanupPartTmp = false

	if err := os.Rename(metaTmpPath, metaPath); err != nil {
		return PartitionManifest{}, storage.NewIoError(metaPath, err)
	}
	cleanupMetaTmp = false

	_ = fsyncDir(w.dir)
	return manifest, nil
}

// ReadPartition streams ArchivedMessage records from YYYY-MM.ndjson.zst in order.
// Returning ErrStopIteration from fn terminates iteration cleanly with a nil error.
// If the partition file does not exist, ReadPartition returns os.ErrNotExist.
func ReadPartition(dir, month string, fn func(ArchivedMessage) error) error {
	if !IsValidMonth(month) {
		return fmt.Errorf("invalid archive partition month %q", month)
	}
	partPath := PartitionPath(dir, month)
	f, err := os.Open(partPath)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return err
		}
		return storage.NewIoError(partPath, err)
	}
	defer func() { _ = f.Close() }()

	zr, err := zstd.NewReader(f, zstd.WithDecoderLowmem(true))
	if err != nil {
		return storage.NewIoError(partPath, fmt.Errorf("open zstd reader: %w", err))
	}
	defer zr.Close()

	br := bufio.NewReader(zr)
	for {
		line, readErr := br.ReadBytes('\n')
		trimmed := bytes.TrimSpace(line)
		if len(trimmed) > 0 {
			rec, err := UnmarshalArchivedMessage(trimmed)
			if err != nil {
				return err
			}
			if err := fn(rec); err != nil {
				if errors.Is(err, ErrStopIteration) {
					return nil
				}
				return err
			}
		}
		if errors.Is(readErr, io.EOF) {
			return nil
		}
		if readErr != nil {
			return storage.NewIoError(partPath, readErr)
		}
	}
}

// ReadPartitionArchivedMessages decodes all ArchivedMessage records from YYYY-MM.ndjson.zst.
func ReadPartitionArchivedMessages(dir, month string) ([]ArchivedMessage, error) {
	var out []ArchivedMessage
	if err := ReadPartition(dir, month, func(rec ArchivedMessage) error {
		out = append(out, rec)
		return nil
	}); err != nil {
		return nil, err
	}
	return out, nil
}

// ReadPartitionMessages decodes all core.MessageRecord values from YYYY-MM.ndjson.zst.
func ReadPartitionMessages(dir, month string) ([]core.MessageRecord, error) {
	var out []core.MessageRecord
	if err := ReadPartition(dir, month, func(rec ArchivedMessage) error {
		msg, err := rec.ToMessageRecord()
		if err != nil {
			return err
		}
		out = append(out, msg)
		return nil
	}); err != nil {
		return nil, err
	}
	return out, nil
}

func deduplicateSorted(records []ArchivedMessage) []ArchivedMessage {
	if len(records) <= 1 {
		return records
	}
	out := records[:1]
	for _, rec := range records[1:] {
		if rec.MessageID == out[len(out)-1].MessageID {
			continue
		}
		out = append(out, rec)
	}
	return out
}
