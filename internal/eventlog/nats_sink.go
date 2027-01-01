package eventlog

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"sync/atomic"
	"time"

	"github.com/nats-io/nats.go/jetstream"
)

const (
	// DefaultNATSStream is the canonical local JetStream stream name for append-only domain events.
	DefaultNATSStream = "AG_EVENTS"

	// NATSSubjectWildcard matches every versioned CloudEvents subject published to AG_EVENTS.
	NATSSubjectWildcard = "ag.events.>"

	// DefaultNATSMaxAge is the default retention window (168 hours = 7 days) for AG_EVENTS.
	DefaultNATSMaxAge = 168 * time.Hour

	// DefaultNATSMaxBytes is the default retention byte cap (256 MiB) for AG_EVENTS.
	DefaultNATSMaxBytes int64 = 268435456

	// DefaultNATSDuplicatesWindow is the default MsgID deduplication window on AG_EVENTS.
	DefaultNATSDuplicatesWindow = 2 * time.Minute
)

// NATSSinkOptions configures the local embedded JetStream event stream sink.
type NATSSinkOptions struct {
	// JS is the JetStream client context bound to the local embedded NATS server (required).
	JS jetstream.JetStream
	// Stream is the JetStream stream name (defaults to "AG_EVENTS").
	Stream string
	// MaxAge is the retention max age (defaults to 168h).
	MaxAge time.Duration
	// MaxBytes is the retention byte cap (defaults to 268435456).
	MaxBytes int64
	// Storage selects the JetStream storage backend (zero value is jetstream.FileStorage).
	Storage jetstream.StorageType
	// Duplicates is the MsgID deduplication window (defaults to 2m, clamped to MaxAge).
	Duplicates time.Duration
}

// NATSSink publishes serialized CloudEvents 1.0 NDJSON records to the local JetStream
// stream using jetstream.WithMsgID(event.ID) for idempotent deduplication.
type NATSSink struct {
	js          jetstream.JetStream
	stream      string
	closed      atomic.Bool
	closeCtx    context.Context
	closeCancel context.CancelFunc
}

// NewNATSSink provisions or updates the bounded JetStream stream and returns a ready NATSSink.
func NewNATSSink(ctx context.Context, opts NATSSinkOptions) (*NATSSink, error) {
	if opts.JS == nil {
		return nil, errors.New("eventlog nats sink requires a non-nil jetstream.JetStream")
	}

	streamName := strings.TrimSpace(opts.Stream)
	if streamName == "" {
		streamName = DefaultNATSStream
	}
	maxAge := opts.MaxAge
	if maxAge <= 0 {
		maxAge = DefaultNATSMaxAge
	}
	maxBytes := opts.MaxBytes
	if maxBytes <= 0 {
		maxBytes = DefaultNATSMaxBytes
	}
	dupWindow := opts.Duplicates
	if dupWindow <= 0 {
		dupWindow = DefaultNATSDuplicatesWindow
	}
	dupWindow = min(dupWindow, maxAge)

	_, err := opts.JS.CreateOrUpdateStream(ctx, jetstream.StreamConfig{
		Name:       streamName,
		Subjects:   []string{NATSSubjectWildcard},
		Retention:  jetstream.LimitsPolicy,
		MaxAge:     maxAge,
		MaxBytes:   maxBytes,
		Storage:    opts.Storage,
		Duplicates: dupWindow,
	})
	if err != nil {
		return nil, fmt.Errorf("create or update JetStream stream %q: %w", streamName, err)
	}

	closeCtx, closeCancel := context.WithCancel(context.Background())
	return &NATSSink{
		js:          opts.JS,
		stream:      streamName,
		closeCtx:    closeCtx,
		closeCancel: closeCancel,
	}, nil
}

// Name returns the canonical sink identifier.
func (*NATSSink) Name() string { return "nats" }

// Stream returns the configured JetStream stream name.
func (s *NATSSink) Stream() string { return s.stream }

// EnvelopeNATSSubject derives the canonical JetStream subject
// `ag.events.<node>.<category>.<action>.<version>` from an Envelope's source URN and type.
func EnvelopeNATSSubject(event Envelope) (string, error) {
	spec, ok := LookupSpecByCloudEventsType(event.Type)
	if !ok {
		return "", fmt.Errorf("unregistered CloudEvents type %q", event.Type)
	}
	nodeID := DefaultNodeID
	if strings.HasPrefix(event.Source, SourcePrefix) {
		nodeID = EffectiveNodeID(strings.TrimPrefix(event.Source, SourcePrefix))
	}
	return NATSSubject(nodeID, spec.ShortName)
}

// Write serializes event as compact NDJSON and publishes it to JetStream with MsgID = event.ID.
func (s *NATSSink) Write(ctx context.Context, event Envelope) error {
	if ctx != nil {
		if err := ctx.Err(); err != nil {
			return err
		}
	}
	if s.closed.Load() {
		return ErrSinkClosed
	}
	if strings.TrimSpace(event.ID) == "" {
		return errors.New("eventlog nats sink requires non-empty event.ID for MsgID deduplication")
	}

	subject, err := EnvelopeNATSSubject(event)
	if err != nil {
		return err
	}
	payload, err := event.MarshalNDJSON()
	if err != nil {
		return err
	}

	pubCtx := ctx
	if pubCtx == nil {
		pubCtx = context.Background()
	}
	if s.closeCtx != nil {
		var cancel context.CancelFunc
		pubCtx, cancel = context.WithCancel(pubCtx)
		defer cancel()
		stopAfter := context.AfterFunc(s.closeCtx, cancel)
		defer stopAfter()
	}
	if s.closed.Load() {
		return ErrSinkClosed
	}

	if _, err := s.js.Publish(pubCtx, subject, payload, jetstream.WithMsgID(event.ID)); err != nil {
		return fmt.Errorf("publish event %s to JetStream subject %q: %w", event.ID, subject, err)
	}
	return nil
}

// Close marks the sink closed and cancels any in-flight publishes without closing the
// caller-owned NATS connection or blocking on stalled JetStream publishes.
func (s *NATSSink) Close(_ context.Context) error {
	s.closed.Store(true)
	if s.closeCancel != nil {
		s.closeCancel()
	}
	return nil
}
