package eventlog

import (
	"bytes"
	"crypto/rand"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"strings"
	"time"

	"github.com/google/uuid"
)

// TimestampFormat formats UTC instants as RFC 3339 nanosecond timestamps with explicit Z suffix.
const TimestampFormat = "2006-01-02T15:04:05.000000000Z"

// Envelope is a dependency-free CloudEvents 1.0 JSON record carrying an immutable typed payload.
type Envelope struct {
	SpecVersion     string          `json:"specversion"`
	ID              string          `json:"id"`
	Time            string          `json:"time"`
	Source          string          `json:"source"`
	Type            string          `json:"type"`
	Subject         string          `json:"subject"`
	DataContentType string          `json:"datacontenttype"`
	DataSchema      string          `json:"dataschema"`
	Data            json.RawMessage `json:"data"`
}

// MarshalNDJSON encodes the envelope as a compact single-line JSON record suitable for NDJSON sinks.
func (e Envelope) MarshalNDJSON() ([]byte, error) {
	raw, err := json.Marshal(e)
	if err != nil {
		return nil, fmt.Errorf("marshal CloudEvents envelope: %w", err)
	}
	var compact bytes.Buffer
	compact.Grow(len(raw))
	if err := json.Compact(&compact, raw); err != nil {
		return nil, fmt.Errorf("compact CloudEvents envelope: %w", err)
	}
	return compact.Bytes(), nil
}

// FormatTimestamp renders t in UTC as RFC 3339 with nanosecond precision.
func FormatTimestamp(t time.Time) string {
	return t.UTC().Format(TimestampFormat)
}

// NewUUIDv7At constructs an RFC 9562 UUIDv7 using the provided UTC timestamp and randomness reader.
// Passing a deterministic clock and io.Reader produces reproducible UUIDv7 values in tests.
func NewUUIDv7At(t time.Time, r io.Reader) (uuid.UUID, error) {
	if r == nil {
		r = rand.Reader
	}
	var u uuid.UUID
	ms := t.UTC().UnixMilli()
	if ms < 0 {
		return uuid.Nil, fmt.Errorf("cannot encode negative unix millisecond timestamp %d into UUIDv7", ms)
	}
	var tsBytes [8]byte
	binary.BigEndian.PutUint64(tsBytes[:], uint64(ms))
	// 48-bit big-endian Unix timestamp in milliseconds occupies bytes 0..5.
	copy(u[0:6], tsBytes[2:8])
	if _, err := io.ReadFull(r, u[6:16]); err != nil {
		return uuid.Nil, fmt.Errorf("read UUIDv7 entropy: %w", err)
	}
	// Set version 7 (0111) in the high nibble of byte 6.
	u[6] = (u[6] & 0x0f) | 0x70
	// Set RFC 4122/9562 variant (10xx) in the top two bits of byte 8.
	u[8] = (u[8] & 0x3f) | 0x80
	return u, nil
}

// BuilderOptions configures a CloudEvents 1.0 Envelope Builder.
type BuilderOptions struct {
	// NodeID identifies the local node in the source URN (empty defaults to "local").
	NodeID string
	// IncludeBody controls whether raw bodies/notes are emitted alongside byte length and SHA-256.
	IncludeBody bool
	// Now returns the current UTC instant (nil defaults to time.Now).
	Now func() time.Time
	// Rand supplies entropy for UUIDv7 generation (nil defaults to crypto/rand.Reader).
	Rand io.Reader
}

// Builder constructs immutable, schema-pinned CloudEvents 1.0 envelopes with
// injectable clock/entropy and consistent body-redaction policy.
type Builder struct {
	nodeID      string
	source      string
	includeBody bool
	now         func() time.Time
	rand        io.Reader
}

// NewBuilder creates a Builder with the provided options.
func NewBuilder(opts BuilderOptions) *Builder {
	nowFn := opts.Now
	if nowFn == nil {
		nowFn = time.Now
	}
	randReader := opts.Rand
	if randReader == nil {
		randReader = rand.Reader
	}
	nodeID := EffectiveNodeID(opts.NodeID)
	return &Builder{
		nodeID:      nodeID,
		source:      SourceURI(nodeID),
		includeBody: opts.IncludeBody,
		now:         nowFn,
		rand:        randReader,
	}
}

// NodeID returns the builder's effective node ID.
func (b *Builder) NodeID() string {
	return b.nodeID
}

// Source returns the builder's canonical CloudEvents source URN.
func (b *Builder) Source() string {
	return b.source
}

// IncludeBody reports whether the builder emits raw message bodies/notes.
func (b *Builder) IncludeBody() bool {
	return b.includeBody
}

// Build wraps a typed payload into a CloudEvents 1.0 Envelope for the registered EventType.
func (b *Builder) Build(eventType EventType, subject string, payload any) (Envelope, error) {
	spec, ok := LookupSpec(eventType)
	if !ok {
		return Envelope{}, fmt.Errorf("unregistered event type %q", eventType)
	}
	trimmedSubject := strings.TrimSpace(subject)
	if trimmedSubject == "" {
		return Envelope{}, fmt.Errorf("event %q requires a non-empty subject", eventType)
	}
	now := b.now().UTC()
	id, err := NewUUIDv7At(now, b.rand)
	if err != nil {
		return Envelope{}, err
	}
	rawData, err := json.Marshal(payload)
	if err != nil {
		return Envelope{}, fmt.Errorf("marshal payload for %q: %w", eventType, err)
	}
	return Envelope{
		SpecVersion:     SpecVersion,
		ID:              id.String(),
		Time:            FormatTimestamp(now),
		Source:          b.source,
		Type:            spec.CloudEventsType,
		Subject:         trimmedSubject,
		DataContentType: DataContentTypeJSON,
		DataSchema:      spec.DataSchemaURI,
		Data:            json.RawMessage(rawData),
	}, nil
}
