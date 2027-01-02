// Package archive provides crash-safe monthly zstd-compressed NDJSON archive
// partitions, companion sidecar manifests, and a two-phase compaction sweeper
// for terminal broker messages.
package archive

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"time"

	"github.com/klauspost/compress/zstd"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage"
)

const (
	// ArchiveSchemaVersion is the current schema version embedded in archived NDJSON records.
	ArchiveSchemaVersion = 1

	// PartitionFileExt is the filename suffix for zstd-compressed monthly NDJSON partitions.
	PartitionFileExt = ".ndjson.zst"

	// ManifestFileExt is the filename suffix for companion partition manifests.
	ManifestFileExt = ".meta.json"

	// MonthLayout is the UTC partition month format (YYYY-MM).
	MonthLayout = "2006-01"

	archiveDirMode  os.FileMode = 0o700
	archiveFileMode os.FileMode = 0o600
)

// PartitionManifest is the companion YYYY-MM.meta.json sidecar describing a sealed
// monthly archive partition for O(1) query pruning and integrity verification.
type PartitionManifest struct {
	Month             string `json:"month"`
	MessageCount      uint64 `json:"message_count"`
	MinID             int64  `json:"min_id"`
	MaxID             int64  `json:"max_id"`
	MinCreatedAtMs    int64  `json:"min_created_at_ms"`
	MaxCreatedAtMs    int64  `json:"max_created_at_ms"`
	CompressedBytes   int64  `json:"compressed_bytes"`
	UncompressedBytes int64  `json:"uncompressed_bytes"`
	SHA256            string `json:"sha256"`
}

// ArchivedMessage is the deterministic v1 canonical NDJSON representation of a sealed
// terminal core.MessageRecord.
type ArchivedMessage struct {
	ArchiveSchemaVersion int    `json:"archive_schema_version"`
	ID                   string `json:"id"`
	Time                 string `json:"time"`
	MessageID            int64  `json:"message_id"`
	core.MessageRecordPayloadV1
}

// DeterministicArchiveUUIDv7 derives a deterministic RFC 9562 UUIDv7 from (createdAt, messageID)
// via eventlog.NewUUIDv7At so crash retries and repeated exports remain byte-idempotent.
func DeterministicArchiveUUIDv7(createdAt core.TimestampMs, messageID core.MessageId) (string, error) {
	ts := time.UnixMilli(createdAt.Int64()).UTC()
	var seed [39]byte
	copy(seed[:23], "agentelegraph-archivev1")
	binary.BigEndian.PutUint64(seed[23:31], uint64(createdAt.Int64()))
	binary.BigEndian.PutUint64(seed[31:39], uint64(messageID.Int64()))
	entropy := sha256.Sum256(seed[:])
	u, err := eventlog.NewUUIDv7At(ts, bytes.NewReader(entropy[:]))
	if err != nil {
		return "", fmt.Errorf("derive archive UUIDv7 for message %d: %w", messageID.Int64(), err)
	}
	return u.String(), nil
}

// NewArchivedMessage projects a core.MessageRecord into a canonical ArchivedMessage DTO.
func NewArchivedMessage(msg core.MessageRecord) (ArchivedMessage, error) {
	archiveID, err := DeterministicArchiveUUIDv7(msg.CreatedAt, msg.ID)
	if err != nil {
		return ArchivedMessage{}, err
	}
	createdTime := eventlog.FormatTimestamp(time.UnixMilli(msg.CreatedAt.Int64()).UTC())
	return ArchivedMessage{
		ArchiveSchemaVersion:   ArchiveSchemaVersion,
		ID:                     archiveID,
		Time:                   createdTime,
		MessageID:              msg.ID.Int64(),
		MessageRecordPayloadV1: core.NewMessageRecordPayloadV1(msg),
	}, nil
}

// ToMessageRecord converts an ArchivedMessage back into a validated core.MessageRecord.
func (a ArchivedMessage) ToMessageRecord() (core.MessageRecord, error) {
	if a.ArchiveSchemaVersion != ArchiveSchemaVersion {
		return core.MessageRecord{}, storage.NewSerializationError(
			fmt.Errorf("unsupported archive_schema_version %d (expected %d)", a.ArchiveSchemaVersion, ArchiveSchemaVersion),
		)
	}
	msg, err := a.MessageRecordPayloadV1.ToMessageRecord(a.MessageID)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	return msg, nil
}

// MarshalNDJSON encodes a as a deterministic single-line JSON record without a trailing newline.
func (a ArchivedMessage) MarshalNDJSON() ([]byte, error) {
	raw, err := json.Marshal(a)
	if err != nil {
		return nil, storage.NewSerializationError(fmt.Errorf("marshal archived message %d: %w", a.MessageID, err))
	}
	var compact bytes.Buffer
	compact.Grow(len(raw))
	if err := json.Compact(&compact, raw); err != nil {
		return nil, storage.NewSerializationError(fmt.Errorf("compact archived message %d: %w", a.MessageID, err))
	}
	return compact.Bytes(), nil
}

// UnmarshalArchivedMessage decodes and validates a single canonical NDJSON archive line.
func UnmarshalArchivedMessage(line []byte) (ArchivedMessage, error) {
	var rec ArchivedMessage
	if err := json.Unmarshal(line, &rec); err != nil {
		return ArchivedMessage{}, storage.NewSerializationError(fmt.Errorf("unmarshal archived message: %w", err))
	}
	if rec.ArchiveSchemaVersion != ArchiveSchemaVersion {
		return ArchivedMessage{}, storage.NewSerializationError(
			fmt.Errorf("unsupported archive_schema_version %d (expected %d)", rec.ArchiveSchemaVersion, ArchiveSchemaVersion),
		)
	}
	return rec, nil
}

// MonthForTimestamp returns the UTC YYYY-MM partition key for ts.
func MonthForTimestamp(ts core.TimestampMs) string {
	return time.UnixMilli(ts.Int64()).UTC().Format(MonthLayout)
}

// IsValidMonth reports whether month is a canonical YYYY-MM partition key.
func IsValidMonth(month string) bool {
	if len(month) != len(MonthLayout) {
		return false
	}
	parsed, err := time.Parse(MonthLayout, month)
	if err != nil {
		return false
	}
	return parsed.Format(MonthLayout) == month
}

// PartitionPath returns the full filesystem path to the monthly .ndjson.zst partition file.
func PartitionPath(dir, month string) string {
	return filepath.Join(dir, month+PartitionFileExt)
}

// ManifestPath returns the full filesystem path to the monthly .meta.json manifest file.
func ManifestPath(dir, month string) string {
	return filepath.Join(dir, month+ManifestFileExt)
}

// ReadManifest reads YYYY-MM.meta.json for month. If the manifest file is missing,
// corrupt, or stale relative to the on-disk YYYY-MM.ndjson.zst file size (for example
// after a crash between renaming the partition and renaming the manifest), ReadManifest
// transparently reconstructs the manifest by streaming YYYY-MM.ndjson.zst and atomically
// persists the rebuilt sidecar.
func ReadManifest(dir, month string) (PartitionManifest, error) {
	if !IsValidMonth(month) {
		return PartitionManifest{}, fmt.Errorf("invalid archive partition month %q", month)
	}
	metaPath := ManifestPath(dir, month)
	partPath := PartitionPath(dir, month)

	rebuildAndPersist := func() (PartitionManifest, error) {
		rebuilt, rebuildErr := RebuildManifest(dir, month)
		if rebuildErr != nil {
			return PartitionManifest{}, rebuildErr
		}
		// Persist reconstructed manifest only when the on-disk partition size still matches
		// what we hashed so a concurrent sealMonth rename is never overwritten with an older
		// sidecar.
		if partInfo, statErr := os.Stat(partPath); statErr == nil && partInfo.Size() == rebuilt.CompressedBytes {
			_ = WriteManifestAtomic(dir, rebuilt)
		}
		return rebuilt, nil
	}

	raw, err := os.ReadFile(metaPath)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return rebuildAndPersist()
		}
		return PartitionManifest{}, storage.NewIoError(metaPath, err)
	}

	partInfo, statErr := os.Stat(partPath)
	if statErr != nil {
		if errors.Is(statErr, os.ErrNotExist) {
			return PartitionManifest{}, statErr
		}
		return PartitionManifest{}, storage.NewIoError(partPath, statErr)
	}

	var manifest PartitionManifest
	if err := json.Unmarshal(raw, &manifest); err != nil {
		return rebuildAndPersist()
	}
	if manifest.Month != month || manifest.CompressedBytes != partInfo.Size() {
		return rebuildAndPersist()
	}
	return manifest, nil
}

// RebuildManifest reconstructs a PartitionManifest by streaming and hashing YYYY-MM.ndjson.zst.
func RebuildManifest(dir, month string) (PartitionManifest, error) {
	if !IsValidMonth(month) {
		return PartitionManifest{}, fmt.Errorf("invalid archive partition month %q", month)
	}
	partPath := PartitionPath(dir, month)
	f, err := os.Open(partPath)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return PartitionManifest{}, err
		}
		return PartitionManifest{}, storage.NewIoError(partPath, err)
	}
	defer func() { _ = f.Close() }()

	hasher := sha256.New()
	var compressedBytes int64
	rawCounter := &countingReader{r: io.TeeReader(f, hasher), n: &compressedBytes}

	zr, err := zstd.NewReader(rawCounter, zstd.WithDecoderLowmem(true))
	if err != nil {
		return PartitionManifest{}, storage.NewIoError(partPath, fmt.Errorf("open zstd reader: %w", err))
	}
	defer zr.Close()

	var uncompressedBytes int64
	uncompCounter := &countingReader{r: zr, n: &uncompressedBytes}
	br := bufio.NewReader(uncompCounter)

	manifest := PartitionManifest{Month: month}
	for {
		line, readErr := br.ReadBytes('\n')
		trimmed := bytes.TrimSpace(line)
		if len(trimmed) > 0 {
			rec, err := UnmarshalArchivedMessage(trimmed)
			if err != nil {
				return PartitionManifest{}, err
			}
			manifest.observeRecord(rec)
		}
		if errors.Is(readErr, io.EOF) {
			break
		}
		if readErr != nil {
			return PartitionManifest{}, storage.NewIoError(partPath, readErr)
		}
	}

	// Drain any trailing bytes from the underlying file so compressedBytes and sha256
	// match the full on-disk .ndjson.zst file exactly.
	if _, err := io.Copy(io.Discard, rawCounter); err != nil {
		return PartitionManifest{}, storage.NewIoError(partPath, err)
	}

	manifest.CompressedBytes = compressedBytes
	manifest.UncompressedBytes = uncompressedBytes
	manifest.SHA256 = hex.EncodeToString(hasher.Sum(nil))
	return manifest, nil
}

// WriteManifestAtomic writes manifest to YYYY-MM.meta.json using a unique 0o600 temp file,
// fsync, atomic rename, and directory fsync.
func WriteManifestAtomic(dir string, manifest PartitionManifest) error {
	if !IsValidMonth(manifest.Month) {
		return fmt.Errorf("invalid archive partition month %q", manifest.Month)
	}
	if err := ensureOwnerOnlyDir(dir); err != nil {
		return storage.NewIoError(dir, err)
	}
	raw, err := marshalManifest(manifest)
	if err != nil {
		return err
	}
	finalPath := ManifestPath(dir, manifest.Month)
	tmpPath, err := writeTempFileAndSync(dir, "."+manifest.Month+ManifestFileExt+".*.tmp", raw)
	if err != nil {
		return err
	}
	if err := os.Rename(tmpPath, finalPath); err != nil {
		_ = os.Remove(tmpPath)
		return storage.NewIoError(finalPath, err)
	}
	_ = fsyncDir(dir)
	return nil
}

// ListPartitions returns PartitionManifests for all monthly .ndjson.zst partitions in dir,
// sorted chronologically by Month ascending. Missing manifests are transparently rebuilt.
// If dir does not exist, ListPartitions returns an empty slice and nil error.
func ListPartitions(dir string) ([]PartitionManifest, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return []PartitionManifest{}, nil
		}
		return nil, storage.NewIoError(dir, err)
	}

	months := make([]string, 0, len(entries))
	for _, entry := range entries {
		if entry.IsDir() {
			continue
		}
		name := entry.Name()
		if !strings.HasSuffix(name, PartitionFileExt) {
			continue
		}
		month := strings.TrimSuffix(name, PartitionFileExt)
		if !IsValidMonth(month) {
			continue
		}
		months = append(months, month)
	}
	slices.Sort(months)

	manifests := make([]PartitionManifest, 0, len(months))
	for _, month := range months {
		m, err := ReadManifest(dir, month)
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				// Partition was concurrently purged; degrade cleanly.
				continue
			}
			return nil, err
		}
		manifests = append(manifests, m)
	}
	return manifests, nil
}

func (m *PartitionManifest) observeRecord(rec ArchivedMessage) {
	if m.MessageCount == 0 {
		m.MinID = rec.MessageID
		m.MaxID = rec.MessageID
		m.MinCreatedAtMs = rec.CreatedAtMs
		m.MaxCreatedAtMs = rec.CreatedAtMs
	} else {
		if rec.MessageID < m.MinID {
			m.MinID = rec.MessageID
		}
		if rec.MessageID > m.MaxID {
			m.MaxID = rec.MessageID
		}
		if rec.CreatedAtMs < m.MinCreatedAtMs {
			m.MinCreatedAtMs = rec.CreatedAtMs
		}
		if rec.CreatedAtMs > m.MaxCreatedAtMs {
			m.MaxCreatedAtMs = rec.CreatedAtMs
		}
	}
	m.MessageCount++
}

func marshalManifest(manifest PartitionManifest) ([]byte, error) {
	raw, err := json.MarshalIndent(manifest, "", "  ")
	if err != nil {
		return nil, storage.NewSerializationError(fmt.Errorf("marshal manifest %s: %w", manifest.Month, err))
	}
	return append(raw, '\n'), nil
}

func writeTempFileAndSync(dir, pattern string, data []byte) (string, error) {
	f, err := os.CreateTemp(dir, pattern)
	if err != nil {
		return "", storage.NewIoError(dir, err)
	}
	tmpPath := f.Name()
	cleanup := true
	defer func() {
		if cleanup {
			_ = os.Remove(tmpPath)
		}
	}()
	if err := restrictFilePermissions(tmpPath); err != nil {
		_ = f.Close()
		return "", storage.NewIoError(tmpPath, err)
	}
	if _, err := f.Write(data); err != nil {
		_ = f.Close()
		return "", storage.NewIoError(tmpPath, err)
	}
	if err := f.Sync(); err != nil {
		_ = f.Close()
		return "", storage.NewIoError(tmpPath, err)
	}
	if err := f.Close(); err != nil {
		return "", storage.NewIoError(tmpPath, err)
	}
	cleanup = false
	return tmpPath, nil
}

func ensureOwnerOnlyDir(dir string) error {
	if err := os.MkdirAll(dir, archiveDirMode); err != nil {
		return err
	}
	if runtime.GOOS == "windows" {
		return nil
	}
	return os.Chmod(dir, archiveDirMode)
}

func restrictFilePermissions(path string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	return os.Chmod(path, archiveFileMode)
}

func fsyncDir(dir string) error {
	if runtime.GOOS == "windows" {
		return nil
	}
	f, err := os.Open(dir)
	if err != nil {
		return err
	}
	syncErr := f.Sync()
	closeErr := f.Close()
	if syncErr != nil {
		return syncErr
	}
	return closeErr
}

type countingReader struct {
	r io.Reader
	n *int64
}

func (c *countingReader) Read(p []byte) (int, error) {
	k, err := c.r.Read(p)
	*c.n += int64(k)
	return k, err
}

type countingWriter struct {
	n int64
}

func (c *countingWriter) Write(p []byte) (int, error) {
	c.n += int64(len(p))
	return len(p), nil
}
