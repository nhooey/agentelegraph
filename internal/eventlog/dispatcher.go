package eventlog

import "context"

// EventDispatcher receives immutable CloudEvents 1.0 envelopes emitted by the broker
// and routes them to configured zero-coupling sinks.
type EventDispatcher interface {
	Dispatch(ctx context.Context, event Envelope) error
	Close(ctx context.Context) error
}

// Sink writes a single CloudEvents 1.0 envelope to an independent output destination
// (rotating NDJSON file, stdout, or local embedded JetStream stream).
type Sink interface {
	Name() string
	Write(ctx context.Context, event Envelope) error
	Close(ctx context.Context) error
}

// NoopDispatcher is a zero-overhead EventDispatcher used when event_log.enabled is false.
type NoopDispatcher struct{}

// Dispatch discards event and returns nil.
func (NoopDispatcher) Dispatch(context.Context, Envelope) error { return nil }

// Close is a no-op and returns nil.
func (NoopDispatcher) Close(context.Context) error { return nil }
