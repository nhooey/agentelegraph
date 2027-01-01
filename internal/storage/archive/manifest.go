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
	"maps"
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
	ArchiveSchemaVersion     int               `json:"archive_schema_version"`
	ID                       string            `json:"id"`
	Time                     string            `json:"time"`
	MessageID                int64             `json:"message_id"`
	FromSession              string            `json:"from_session"`
	ToSession                string            `json:"to_session"`
	ThreadID                 *string           `json:"thread_id,omitempty"`
	IdempotencyKey           *string           `json:"idempotency_key,omitempty"`
	Body                     string            `json:"body"`
	Metadata                 map[string]string `json:"metadata,omitempty"`
	DeliveryState            string            `json:"delivery_state"`
	DeliveredAtMs            *int64            `json:"delivered_at_ms,omitempty"`
	RevokedAtMs              *int64            `json:"revoked_at_ms,omitempty"`
	CreatedAtMs              int64             `json:"created_at_ms"`
	AckState                 string            `json:"ack_state"`
	AckUpdatedAtMs           *int64            `json:"ack_updated_at_ms,omitempty"`
	AckNote                  *string           `json:"ack_note,omitempty"`
	RequireAck               bool              `json:"require_ack"`
	AckTimeoutSeconds        *uint64           `json:"ack_timeout_seconds,omitempty"`
	AckDeadlineAtMs          *int64            `json:"ack_deadline_at_ms,omitempty"`
	DeliveryAttempts         uint32            `json:"delivery_attempts"`
	AckExpired               bool              `json:"ack_expired"`
	UnreadAlertAtMs          *int64            `json:"unread_alert_at_ms,omitempty"`
	UnreadAlertSentAtMs      *int64            `json:"unread_alert_sent_at_ms,omitempty"`
	AckExpiryAlertSentAtMs   *int64            `json:"ack_expiry_alert_sent_at_ms,omitempty"`
	UnreadSurfacedAtMs       *int64            `json:"unread_surfaced_at_ms,omitempty"`
	UnreadResolvedNotifiedMs *int64            `json:"unread_resolved_notified_at_ms,omitempty"`
	OriginNode               *string           `json:"origin_node,omitempty"`
	OriginMessageID          *int64            `json:"origin_message_id,omitempty"`
	EnvelopeID               *string           `json:"envelope_id,omitempty"`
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

	var idemKey *string
	if msg.IdempotencyKey != nil {
		s := msg.IdempotencyKey.String()
		idemKey = &s
	}
	var originNode *string
	if msg.OriginNode != nil {
		s := msg.OriginNode.String()
		originNode = &s
	}
	var originMsgID *int64
	if msg.OriginMessageID != nil {
		v := msg.OriginMessageID.Int64()
		originMsgID = &v
	}
	var envelopeID *string
	if msg.EnvelopeID != nil {
		s := msg.EnvelopeID.String()
		envelopeID = &s
	}

	return ArchivedMessage{
		ArchiveSchemaVersion:     ArchiveSchemaVersion,
		ID:                       archiveID,
		Time:                     createdTime,
		MessageID:                msg.ID.Int64(),
		FromSession:              msg.FromSession.String(),
		ToSession:                msg.ToSession.String(),
		ThreadID:                 cloneStringPtr(msg.ThreadID),
		IdempotencyKey:           idemKey,
		Body:                     msg.Body,
		Metadata:                 cloneStringMapOrNil(msg.Metadata),
		DeliveryState:            string(msg.Status.State()),
		DeliveredAtMs:            timestampPtrToInt64Ptr(msg.Status.DeliveredAt()),
		RevokedAtMs:              timestampPtrToInt64Ptr(msg.Status.RevokedAt()),
		CreatedAtMs:              msg.CreatedAt.Int64(),
		AckState:                 string(msg.AckState),
		AckUpdatedAtMs:           timestampPtrToInt64Ptr(msg.AckUpdatedAtMs),
		AckNote:                  cloneStringPtr(msg.AckNote),
		RequireAck:               msg.RequireAck,
		AckTimeoutSeconds:        cloneUint64Ptr(msg.AckTimeoutSeconds),
		AckDeadlineAtMs:          timestampPtrToInt64Ptr(msg.AckDeadlineAtMs),
		DeliveryAttempts:         msg.DeliveryAttempts,
		AckExpired:               msg.AckExpired,
		UnreadAlertAtMs:          timestampPtrToInt64Ptr(msg.UnreadAlertAt),
		UnreadAlertSentAtMs:      timestampPtrToInt64Ptr(msg.UnreadAlertSentAt),
		AckExpiryAlertSentAtMs:   timestampPtrToInt64Ptr(msg.AckExpiryAlertSentAt),
		UnreadSurfacedAtMs:       timestampPtrToInt64Ptr(msg.UnreadSurfacedAt),
		UnreadResolvedNotifiedMs: timestampPtrToInt64Ptr(msg.UnreadResolvedNotifiedAt),
		OriginNode:               originNode,
		OriginMessageID:          originMsgID,
		EnvelopeID:               envelopeID,
	}, nil
}

// ToMessageRecord converts an ArchivedMessage back into a validated core.MessageRecord.
func (a ArchivedMessage) ToMessageRecord() (core.MessageRecord, error) {
	if a.ArchiveSchemaVersion != ArchiveSchemaVersion {
		return core.MessageRecord{}, storage.NewSerializationError(
			fmt.Errorf("unsupported archive_schema_version %d (expected %d)", a.ArchiveSchemaVersion, ArchiveSchemaVersion),
		)
	}
	id, err := core.NewMessageId(a.MessageID)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	fromSession, err := core.ParseSessionId(a.FromSession)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	toSession, err := core.ParseSessionId(a.ToSession)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	var idemKey *core.IdempotencyKey
	if a.IdempotencyKey != nil {
		parsed, err := core.ParseIdempotencyKey(*a.IdempotencyKey)
		if err != nil {
			return core.MessageRecord{}, storage.NewSerializationError(err)
		}
		idemKey = &parsed
	}
	deliveryState, err := core.ParseDeliveryState(a.DeliveryState)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	deliveredAt, err := int64PtrToTimestampPtr(a.DeliveredAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	revokedAt, err := int64PtrToTimestampPtr(a.RevokedAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	status, err := core.DeliveryStatusFromParts(deliveryState, deliveredAt, revokedAt)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	createdAt, err := core.NewTimestampMs(a.CreatedAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	ackState, err := core.ParseAckState(a.AckState)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	ackUpdatedAt, err := int64PtrToTimestampPtr(a.AckUpdatedAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	ackDeadlineAt, err := int64PtrToTimestampPtr(a.AckDeadlineAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	unreadAlertAt, err := int64PtrToTimestampPtr(a.UnreadAlertAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	unreadAlertSentAt, err := int64PtrToTimestampPtr(a.UnreadAlertSentAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	ackExpiryAlertSentAt, err := int64PtrToTimestampPtr(a.AckExpiryAlertSentAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	unreadSurfacedAt, err := int64PtrToTimestampPtr(a.UnreadSurfacedAtMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	unreadResolvedNotifiedAt, err := int64PtrToTimestampPtr(a.UnreadResolvedNotifiedMs)
	if err != nil {
		return core.MessageRecord{}, storage.NewSerializationError(err)
	}
	var originNode *core.NodeId
	if a.OriginNode != nil {
		parsed, err := core.ParseNodeId(*a.OriginNode)
		if err != nil {
			return core.MessageRecord{}, storage.NewSerializationError(err)
		}
		originNode = &parsed
	}
	var originMsgID *core.MessageId
	if a.OriginMessageID != nil {
		parsed, err := core.NewMessageId(*a.OriginMessageID)
		if err != nil {
			return core.MessageRecord{}, storage.NewSerializationError(err)
		}
		originMsgID = &parsed
	}
	var envelopeID *core.EnvelopeId
	if a.EnvelopeID != nil {
		parsed, err := core.ParseEnvelopeId(*a.EnvelopeID)
		if err != nil {
			return core.MessageRecord{}, storage.NewSerializationError(err)
		}
		envelopeID = &parsed
	}

	return core.MessageRecord{
		ID:                       id,
		FromSession:              fromSession,
		ToSession:                toSession,
		ThreadID:                 cloneStringPtr(a.ThreadID),
		IdempotencyKey:           idemKey,
		Body:                     a.Body,
		Metadata:                 cloneStringMap(a.Metadata),
		Status:                   status,
		CreatedAt:                createdAt,
		AckState:                 ackState,
		AckUpdatedAtMs:           ackUpdatedAt,
		AckNote:                  cloneStringPtr(a.AckNote),
		RequireAck:               a.RequireAck,
		AckTimeoutSeconds:        cloneUint64Ptr(a.AckTimeoutSeconds),
		AckDeadlineAtMs:          ackDeadlineAt,
		DeliveryAttempts:         a.DeliveryAttempts,
		AckExpired:               a.AckExpired,
		UnreadAlertAt:            unreadAlertAt,
		UnreadAlertSentAt:        unreadAlertSentAt,
		AckExpiryAlertSentAt:     ackExpiryAlertSentAt,
		UnreadSurfacedAt:         unreadSurfacedAt,
		UnreadResolvedNotifiedAt: unreadResolvedNotifiedAt,
		OriginNode:               originNode,
		OriginMessageID:          originMsgID,
		EnvelopeID:               envelopeID,
	}, nil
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

func timestampPtrToInt64Ptr(p *core.TimestampMs) *int64 {
	if p == nil {
		return nil
	}
	v := p.Int64()
	return &v
}

func int64PtrToTimestampPtr(p *int64) (*core.TimestampMs, error) {
	if p == nil {
		return nil, nil
	}
	ts, err := core.NewTimestampMs(*p)
	if err != nil {
		return nil, err
	}
	return &ts, nil
}

func cloneStringPtr(p *string) *string {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneUint64Ptr(p *uint64) *uint64 {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}

func cloneStringMap(m map[string]string) map[string]string {
	if m == nil {
		return map[string]string{}
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
}

func cloneStringMapOrNil(m map[string]string) map[string]string {
	if len(m) == 0 {
		return nil
	}
	out := make(map[string]string, len(m))
	maps.Copy(out, m)
	return out
}
