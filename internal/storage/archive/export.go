package archive

import (
	"bytes"
	"cmp"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/retention"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
)

// ExportFormat selects the downstream-agnostic wire format emitted by Export.
type ExportFormat string

const (
	// ExportFormatCloudEvents emits CloudEvents 1.0 NDJSON envelopes validated against
	// schemas/events/v1/message.sent.v1.schema.json.
	ExportFormatCloudEvents ExportFormat = "cloudevents"

	// ExportFormatJSONL emits canonical single-line JSON MessageRecord snapshots.
	ExportFormatJSONL ExportFormat = "jsonl"
)

// ParseExportFormat parses a CLI or config export format name.
func ParseExportFormat(raw string) (ExportFormat, error) {
	switch ExportFormat(strings.ToLower(strings.TrimSpace(raw))) {
	case "", ExportFormatCloudEvents:
		return ExportFormatCloudEvents, nil
	case ExportFormatJSONL:
		return ExportFormatJSONL, nil
	default:
		return "", fmt.Errorf("invalid export format %q (expected %q or %q)", raw, ExportFormatCloudEvents, ExportFormatJSONL)
	}
}

// ExportOptions configures deterministic streaming archive export.
type ExportOptions struct {
	// Format selects CloudEvents 1.0 NDJSON ("cloudevents", default) or canonical JSONL ("jsonl").
	Format ExportFormat
	// IncludeBody emits raw message bodies and ack notes when true; defaults to false (redacted).
	IncludeBody bool
	// After restricts exported records to CreatedAtMs >= After.UTC().UnixMilli() when non-nil.
	After *time.Time
	// Before restricts exported records to CreatedAtMs <= Before.UTC().UnixMilli() when non-nil.
	Before *time.Time
	// NodeID sets the CloudEvents source URN node identifier (empty defaults to "local").
	NodeID string
}

// ExportResult reports structured counts from a completed Export call.
type ExportResult struct {
	Format            ExportFormat `json:"format"`
	RecordsExported   uint64       `json:"records_exported"`
	PartitionsScanned int          `json:"partitions_scanned"`
	BytesWritten      int64        `json:"bytes_written"`
}

// ExportedJSONLRecord is the canonical single-line JSON MessageRecord snapshot emitted
// by ExportFormatJSONL. Raw body and ack_note are omitted unless IncludeBody is true,
// while body_bytes and body_sha256 are always populated. It structurally excludes
// session_secret fields.
type ExportedJSONLRecord struct {
	ArchiveSchemaVersion     int               `json:"archive_schema_version"`
	ID                       string            `json:"id"`
	Time                     string            `json:"time"`
	MessageID                int64             `json:"message_id"`
	FromSession              string            `json:"from_session"`
	ToSession                string            `json:"to_session"`
	ThreadID                 *string           `json:"thread_id,omitempty"`
	IdempotencyKey           *string           `json:"idempotency_key,omitempty"`
	BodyBytes                int               `json:"body_bytes"`
	BodySHA256               string            `json:"body_sha256"`
	Body                     *string           `json:"body,omitempty"`
	Metadata                 map[string]string `json:"metadata,omitempty"`
	DeliveryState            string            `json:"delivery_state"`
	DeliveredAtMs            *int64            `json:"delivered_at_ms,omitempty"`
	RevokedAtMs              *int64            `json:"revoked_at_ms,omitempty"`
	CreatedAtMs              int64             `json:"created_at_ms"`
	AckState                 string            `json:"ack_state"`
	AckUpdatedAtMs           *int64            `json:"ack_updated_at_ms,omitempty"`
	AckNoteBytes             int               `json:"ack_note_bytes,omitempty"`
	AckNoteSHA256            *string           `json:"ack_note_sha256,omitempty"`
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

// NewExportedJSONLRecord projects an ArchivedMessage into a redaction-aware JSONL snapshot.
func NewExportedJSONLRecord(rec ArchivedMessage, includeBody bool) ExportedJSONLRecord {
	bodyProj := eventlog.ProjectBody(rec.Body, includeBody)
	noteBytes, noteSHA, projectedNote := eventlog.ProjectOptionalNote(rec.AckNote, includeBody)
	return ExportedJSONLRecord{
		ArchiveSchemaVersion:     rec.ArchiveSchemaVersion,
		ID:                       rec.ID,
		Time:                     rec.Time,
		MessageID:                rec.MessageID,
		FromSession:              rec.FromSession,
		ToSession:                rec.ToSession,
		ThreadID:                 cloneStringPtr(rec.ThreadID),
		IdempotencyKey:           cloneStringPtr(rec.IdempotencyKey),
		BodyBytes:                bodyProj.BodyBytes,
		BodySHA256:               bodyProj.BodySHA256,
		Body:                     bodyProj.Body,
		Metadata:                 cloneStringMapOrNil(rec.Metadata),
		DeliveryState:            rec.DeliveryState,
		DeliveredAtMs:            cloneInt64Ptr(rec.DeliveredAtMs),
		RevokedAtMs:              cloneInt64Ptr(rec.RevokedAtMs),
		CreatedAtMs:              rec.CreatedAtMs,
		AckState:                 rec.AckState,
		AckUpdatedAtMs:           cloneInt64Ptr(rec.AckUpdatedAtMs),
		AckNoteBytes:             noteBytes,
		AckNoteSHA256:            noteSHA,
		AckNote:                  projectedNote,
		RequireAck:               rec.RequireAck,
		AckTimeoutSeconds:        cloneUint64Ptr(rec.AckTimeoutSeconds),
		AckDeadlineAtMs:          cloneInt64Ptr(rec.AckDeadlineAtMs),
		DeliveryAttempts:         rec.DeliveryAttempts,
		AckExpired:               rec.AckExpired,
		UnreadAlertAtMs:          cloneInt64Ptr(rec.UnreadAlertAtMs),
		UnreadAlertSentAtMs:      cloneInt64Ptr(rec.UnreadAlertSentAtMs),
		AckExpiryAlertSentAtMs:   cloneInt64Ptr(rec.AckExpiryAlertSentAtMs),
		UnreadSurfacedAtMs:       cloneInt64Ptr(rec.UnreadSurfacedAtMs),
		UnreadResolvedNotifiedMs: cloneInt64Ptr(rec.UnreadResolvedNotifiedMs),
		OriginNode:               cloneStringPtr(rec.OriginNode),
		OriginMessageID:          cloneInt64Ptr(rec.OriginMessageID),
		EnvelopeID:               cloneStringPtr(rec.EnvelopeID),
	}
}

// ArchivedMessageToCloudEvent projects an ArchivedMessage into a deterministic CloudEvents 1.0
// Envelope using the record's original UUIDv7 id and RFC 3339ns UTC time so repeated exports
// are byte-idempotent and conform to schemas/events/v1/message.sent.v1.schema.json.
func ArchivedMessageToCloudEvent(rec ArchivedMessage, nodeID string, includeBody bool) (eventlog.Envelope, error) {
	spec, ok := eventlog.LookupSpec(eventlog.TypeMessageSent)
	if !ok {
		return eventlog.Envelope{}, fmt.Errorf("missing event spec for %q", eventlog.TypeMessageSent)
	}

	id := strings.TrimSpace(rec.ID)
	if id == "" {
		createdAt, err := core.NewTimestampMs(rec.CreatedAtMs)
		if err != nil {
			return eventlog.Envelope{}, err
		}
		msgID, err := core.NewMessageId(rec.MessageID)
		if err != nil {
			return eventlog.Envelope{}, err
		}
		derived, err := DeterministicArchiveUUIDv7(createdAt, msgID)
		if err != nil {
			return eventlog.Envelope{}, err
		}
		id = derived
	}

	eventTime := strings.TrimSpace(rec.Time)
	if eventTime == "" {
		eventTime = eventlog.FormatTimestamp(time.UnixMilli(rec.CreatedAtMs).UTC())
	}

	var threadID *string
	if rec.ThreadID != nil && *rec.ThreadID != "" {
		v := *rec.ThreadID
		threadID = &v
	}
	var ackTimeout *uint64
	if rec.AckTimeoutSeconds != nil && *rec.AckTimeoutSeconds >= 1 {
		v := *rec.AckTimeoutSeconds
		ackTimeout = &v
	}

	proj := eventlog.ProjectBody(rec.Body, includeBody)
	payload := eventlog.MessageSentData{
		MessageID:         rec.MessageID,
		FromSession:       rec.FromSession,
		ToSession:         rec.ToSession,
		ThreadID:          threadID,
		RequireAck:        rec.RequireAck,
		AckTimeoutSeconds: ackTimeout,
		Deduplicated:      false,
		BodyBytes:         proj.BodyBytes,
		BodySHA256:        proj.BodySHA256,
		Body:              proj.Body,
	}
	rawData, err := json.Marshal(payload)
	if err != nil {
		return eventlog.Envelope{}, storage.NewSerializationError(fmt.Errorf("marshal CloudEvents payload for message %d: %w", rec.MessageID, err))
	}

	return eventlog.Envelope{
		SpecVersion:     eventlog.SpecVersion,
		ID:              id,
		Time:            eventTime,
		Source:          eventlog.SourceURI(nodeID),
		Type:            spec.CloudEventsType,
		Subject:         fmt.Sprintf("message/%d", rec.MessageID),
		DataContentType: eventlog.DataContentTypeJSON,
		DataSchema:      spec.DataSchemaURI,
		Data:            json.RawMessage(rawData),
	}, nil
}

// Export streams archived records from archiveDir to w ordered deterministically by
// (CreatedAt ASC, MessageId ASC) within optional After/Before inclusive bounds.
func Export(archiveDir string, w io.Writer, opts ExportOptions) (ExportResult, error) {
	if w == nil {
		return ExportResult{}, errors.New("export requires a non-nil writer")
	}
	format, err := ParseExportFormat(string(opts.Format))
	if err != nil {
		return ExportResult{}, err
	}

	var afterMs, beforeMs *int64
	if opts.After != nil {
		v := opts.After.UTC().UnixMilli()
		afterMs = &v
	}
	if opts.Before != nil {
		v := opts.Before.UTC().UnixMilli()
		beforeMs = &v
	}
	if afterMs != nil && beforeMs != nil && *afterMs > *beforeMs {
		return ExportResult{}, fmt.Errorf("invalid time range: --after (%s) must be <= --before (%s)",
			opts.After.UTC().Format(time.RFC3339Nano), opts.Before.UTC().Format(time.RFC3339Nano))
	}

	result := ExportResult{Format: format}
	manifests, err := ListPartitions(archiveDir)
	if err != nil {
		return result, err
	}

	for _, manifest := range manifests {
		if manifest.MessageCount == 0 {
			continue
		}
		if afterMs != nil && manifest.MaxCreatedAtMs < *afterMs {
			continue
		}
		if beforeMs != nil && manifest.MinCreatedAtMs > *beforeMs {
			continue
		}

		result.PartitionsScanned++
		var matched []ArchivedMessage
		readErr := ReadPartition(archiveDir, manifest.Month, func(rec ArchivedMessage) error {
			if afterMs != nil && rec.CreatedAtMs < *afterMs {
				return nil
			}
			if beforeMs != nil && rec.CreatedAtMs > *beforeMs {
				return nil
			}
			matched = append(matched, rec)
			return nil
		})
		if readErr != nil {
			if errors.Is(readErr, os.ErrNotExist) {
				// Partition was concurrently purged; degrade cleanly.
				continue
			}
			return result, readErr
		}

		// Guarantee deterministic (CreatedAt ASC, MessageId ASC) ordering within each month.
		slices.SortFunc(matched, func(a, b ArchivedMessage) int {
			if c := cmp.Compare(a.CreatedAtMs, b.CreatedAtMs); c != 0 {
				return c
			}
			return cmp.Compare(a.MessageID, b.MessageID)
		})

		for _, rec := range matched {
			line, encErr := encodeExportRecord(rec, format, opts.NodeID, opts.IncludeBody)
			if encErr != nil {
				return result, encErr
			}
			n, writeErr := w.Write(line)
			result.BytesWritten += int64(n)
			if writeErr != nil {
				return result, writeErr
			}
			n2, nlErr := w.Write([]byte{'\n'})
			result.BytesWritten += int64(n2)
			if nlErr != nil {
				return result, nlErr
			}
			result.RecordsExported++
		}
	}

	return result, nil
}

// ExportToFile streams archived records atomically to outPath with 0o600 permissions.
func ExportToFile(archiveDir, outPath string, opts ExportOptions) (ExportResult, error) {
	if strings.TrimSpace(outPath) == "" {
		return ExportResult{}, errors.New("export output path must not be empty")
	}
	dir := filepath.Dir(outPath)
	if dir != "" && dir != "." {
		if err := os.MkdirAll(dir, archiveDirMode); err != nil {
			return ExportResult{}, storage.NewIoError(dir, err)
		}
	}

	tmpFile, err := os.CreateTemp(dir, ".archive-export-*.tmp")
	if err != nil {
		return ExportResult{}, storage.NewIoError(dir, err)
	}
	tmpPath := tmpFile.Name()
	cleanup := true
	defer func() {
		if cleanup {
			_ = os.Remove(tmpPath)
		}
	}()

	if err := restrictFilePermissions(tmpPath); err != nil {
		_ = tmpFile.Close()
		return ExportResult{}, storage.NewIoError(tmpPath, err)
	}

	res, exportErr := Export(archiveDir, tmpFile, opts)
	if exportErr != nil {
		_ = tmpFile.Close()
		return res, exportErr
	}
	if err := tmpFile.Sync(); err != nil {
		_ = tmpFile.Close()
		return res, storage.NewIoError(tmpPath, err)
	}
	if err := tmpFile.Close(); err != nil {
		return res, storage.NewIoError(tmpPath, err)
	}
	if err := os.Rename(tmpPath, outPath); err != nil {
		return res, storage.NewIoError(outPath, err)
	}
	cleanup = false
	_ = fsyncDir(dir)
	return res, nil
}

func encodeExportRecord(rec ArchivedMessage, format ExportFormat, nodeID string, includeBody bool) ([]byte, error) {
	switch format {
	case ExportFormatCloudEvents:
		env, err := ArchivedMessageToCloudEvent(rec, nodeID, includeBody)
		if err != nil {
			return nil, err
		}
		return env.MarshalNDJSON()
	case ExportFormatJSONL:
		snap := NewExportedJSONLRecord(rec, includeBody)
		raw, err := json.Marshal(snap)
		if err != nil {
			return nil, storage.NewSerializationError(fmt.Errorf("marshal jsonl record %d: %w", rec.MessageID, err))
		}
		var compact bytes.Buffer
		compact.Grow(len(raw))
		if err := json.Compact(&compact, raw); err != nil {
			return nil, storage.NewSerializationError(fmt.Errorf("compact jsonl record %d: %w", rec.MessageID, err))
		}
		return compact.Bytes(), nil
	default:
		return nil, fmt.Errorf("unsupported export format %q", format)
	}
}

// PurgeOptions selects which sealed monthly archive partitions to delete.
type PurgeOptions struct {
	// All deletes every monthly archive partition when true.
	All bool
	// Before deletes only monthly partitions whose max_created_at_ms <= Before.UTC().UnixMilli().
	// Partitions that partially overlap or postdate Before are skipped and left untouched.
	Before *time.Time
}

// PurgeResult summarizes deleted and skipped monthly archive partitions.
type PurgeResult struct {
	Deleted         []PartitionManifest `json:"deleted"`
	Skipped         []PartitionManifest `json:"skipped"`
	DeletedMessages uint64              `json:"deleted_messages"`
	ReclaimedBytes  int64               `json:"reclaimed_bytes"`
}

// PurgePartitions safely deletes fully enclosed monthly .ndjson.zst and .meta.json files
// from archiveDir. Exactly one of opts.All or opts.Before must be set. Missing archive
// directories return an empty PurgeResult and nil error.
func PurgePartitions(archiveDir string, opts PurgeOptions) (PurgeResult, error) {
	if opts.All && opts.Before != nil {
		return PurgeResult{}, errors.New("purge requires exactly one of --all or --before, not both")
	}
	if !opts.All && opts.Before == nil {
		return PurgeResult{}, errors.New("purge requires either --all or --before")
	}

	result := PurgeResult{
		Deleted: []PartitionManifest{},
		Skipped: []PartitionManifest{},
	}
	manifests, err := ListPartitions(archiveDir)
	if err != nil {
		return result, err
	}

	var beforeMs int64
	if opts.Before != nil {
		beforeMs = opts.Before.UTC().UnixMilli()
	}

	for _, m := range manifests {
		eligible := opts.All || (opts.Before != nil && m.MaxCreatedAtMs <= beforeMs)
		if !eligible {
			result.Skipped = append(result.Skipped, m)
			continue
		}

		partPath := PartitionPath(archiveDir, m.Month)
		if err := os.Remove(partPath); err != nil && !errors.Is(err, os.ErrNotExist) {
			return result, storage.NewIoError(partPath, err)
		}
		metaPath := ManifestPath(archiveDir, m.Month)
		if err := os.Remove(metaPath); err != nil && !errors.Is(err, os.ErrNotExist) {
			return result, storage.NewIoError(metaPath, err)
		}

		result.Deleted = append(result.Deleted, m)
		result.DeletedMessages += m.MessageCount
		result.ReclaimedBytes += m.CompressedBytes
	}

	if len(result.Deleted) > 0 {
		_ = fsyncDir(archiveDir)
	}
	return result, nil
}

// SegmentStatus describes one monthly sealed archive partition for operator inspection.
type SegmentStatus struct {
	Month             string `json:"month"`
	MessageCount      uint64 `json:"message_count"`
	MinID             int64  `json:"min_id"`
	MaxID             int64  `json:"max_id"`
	MinCreatedAtMs    int64  `json:"min_created_at_ms"`
	MaxCreatedAtMs    int64  `json:"max_created_at_ms"`
	MinCreatedAt      string `json:"min_created_at"`
	MaxCreatedAt      string `json:"max_created_at"`
	CompressedBytes   int64  `json:"compressed_bytes"`
	UncompressedBytes int64  `json:"uncompressed_bytes"`
	SHA256            string `json:"sha256"`
}

// ArchiveStatus captures active bbolt and tiered archive storage inventory.
type ArchiveStatus struct {
	BboltPath              string          `json:"bbolt_path"`
	BboltFileBytes         int64           `json:"bbolt_file_bytes"`
	ActiveMessages         uint64          `json:"active_messages"`
	ActiveLiveMessages     uint64          `json:"active_live_messages"`
	ActiveTerminalMessages uint64          `json:"active_terminal_messages"`
	ArchiveDir             string          `json:"archive_dir"`
	SegmentCount           int             `json:"segment_count"`
	ArchivedMessages       uint64          `json:"archived_messages"`
	TotalCompressedBytes   int64           `json:"total_compressed_bytes"`
	TotalUncompressedBytes int64           `json:"total_uncompressed_bytes"`
	Segments               []SegmentStatus `json:"segments"`
}

// InspectStatus inspects active bbolt storage (when store is non-nil) and all monthly
// archive partitions under archiveDir.
func InspectStatus(store *bbolt.BboltStore, archiveDir string) (ArchiveStatus, error) {
	status := ArchiveStatus{
		ArchiveDir: archiveDir,
		Segments:   []SegmentStatus{},
	}

	if store != nil {
		status.BboltPath = store.Path()
		size, err := store.FileSize()
		if err != nil {
			return ArchiveStatus{}, err
		}
		status.BboltFileBytes = size

		snapshot := store.State()
		status.ActiveMessages = uint64(len(snapshot.Messages))
		for _, msg := range snapshot.Messages {
			if retention.IsTerminalMessage(msg) {
				status.ActiveTerminalMessages++
			} else {
				status.ActiveLiveMessages++
			}
		}
	}

	manifests, err := ListPartitions(archiveDir)
	if err != nil {
		return ArchiveStatus{}, err
	}

	status.SegmentCount = len(manifests)
	status.Segments = make([]SegmentStatus, 0, len(manifests))
	for _, m := range manifests {
		status.ArchivedMessages += m.MessageCount
		status.TotalCompressedBytes += m.CompressedBytes
		status.TotalUncompressedBytes += m.UncompressedBytes
		status.Segments = append(status.Segments, SegmentStatus{
			Month:             m.Month,
			MessageCount:      m.MessageCount,
			MinID:             m.MinID,
			MaxID:             m.MaxID,
			MinCreatedAtMs:    m.MinCreatedAtMs,
			MaxCreatedAtMs:    m.MaxCreatedAtMs,
			MinCreatedAt:      time.UnixMilli(m.MinCreatedAtMs).UTC().Format(time.RFC3339),
			MaxCreatedAt:      time.UnixMilli(m.MaxCreatedAtMs).UTC().Format(time.RFC3339),
			CompressedBytes:   m.CompressedBytes,
			UncompressedBytes: m.UncompressedBytes,
			SHA256:            m.SHA256,
		})
	}
	return status, nil
}

func cloneInt64Ptr(p *int64) *int64 {
	if p == nil {
		return nil
	}
	v := *p
	return &v
}
