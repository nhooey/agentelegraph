package eventlog

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
)

// Durability configures how FanoutDispatcher delivers events to configured sinks.
type Durability string

const (
	// DurabilityBestEffort dispatches through a bounded non-blocking queue drained by a worker goroutine.
	DurabilityBestEffort Durability = "best_effort"

	// DurabilitySyncFile writes synchronously to all configured sinks before Dispatch returns.
	DurabilitySyncFile Durability = "sync_file"

	// DefaultBufferSize is the default bounded queue capacity for best_effort dispatch.
	DefaultBufferSize = 1024
)

var (
	// ErrDispatcherClosed is returned when Dispatch is called after Close.
	ErrDispatcherClosed = errors.New("eventlog dispatcher is closed")

	// ErrSinkClosed is returned when Write is called on a closed Sink.
	ErrSinkClosed = errors.New("eventlog sink is closed")

	// ErrQueueFull is returned by best_effort Dispatch when the bounded buffer is full.
	ErrQueueFull = errors.New("eventlog best_effort queue is full")
)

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

// FanoutOptions configures a FanoutDispatcher across zero or more independent Sinks.
type FanoutOptions struct {
	// Durability selects best_effort (default) or sync_file dispatch.
	Durability Durability
	// BufferSize sets the bounded channel capacity for best_effort mode (defaults to DefaultBufferSize).
	BufferSize int
	// Sinks is the list of independent zero-coupling sinks to fan out each envelope to.
	Sinks []Sink
	// OnError is invoked asynchronously when a sink write fails in best_effort mode.
	OnError func(sinkName string, event Envelope, err error)
}

// FanoutDispatcher fans out CloudEvents 1.0 envelopes to independent zero-coupling sinks
// under either bounded non-blocking best_effort backpressure or synchronous sync_file flushing.
type FanoutDispatcher struct {
	durability   Durability
	sinks        []Sink
	onError      func(sinkName string, event Envelope, err error)
	workerCtx    context.Context
	workerCancel context.CancelFunc

	mu      sync.RWMutex
	closed  bool
	ch      chan Envelope
	done    chan struct{}
	dropped atomic.Uint64
}

// NewFanoutDispatcher constructs a FanoutDispatcher for the configured durability mode and sinks.
func NewFanoutDispatcher(opts FanoutOptions) (*FanoutDispatcher, error) {
	durability := opts.Durability
	if durability == "" {
		durability = DurabilityBestEffort
	}
	if durability != DurabilityBestEffort && durability != DurabilitySyncFile {
		return nil, fmt.Errorf("invalid eventlog durability %q (want %q or %q)", durability, DurabilityBestEffort, DurabilitySyncFile)
	}

	sinks := make([]Sink, 0, len(opts.Sinks))
	for _, s := range opts.Sinks {
		if s != nil {
			sinks = append(sinks, s)
		}
	}

	d := &FanoutDispatcher{
		durability: durability,
		sinks:      sinks,
		onError:    opts.OnError,
	}

	if durability == DurabilityBestEffort {
		bufSize := opts.BufferSize
		if bufSize <= 0 {
			bufSize = DefaultBufferSize
		}
		d.workerCtx, d.workerCancel = context.WithCancel(context.Background())
		d.ch = make(chan Envelope, bufSize)
		d.done = make(chan struct{})
		go d.runWorker()
	}

	return d, nil
}

// Dispatch routes event to all configured sinks according to the dispatcher's durability mode.
func (d *FanoutDispatcher) Dispatch(ctx context.Context, event Envelope) error {
	if ctx != nil {
		if err := ctx.Err(); err != nil {
			return err
		}
	}

	d.mu.RLock()
	if d.closed {
		d.mu.RUnlock()
		return ErrDispatcherClosed
	}

	if d.durability == DurabilitySyncFile {
		d.mu.RUnlock()
		return d.writeAll(ctx, event)
	}

	select {
	case d.ch <- event:
		d.mu.RUnlock()
		return nil
	default:
		d.mu.RUnlock()
		d.dropped.Add(1)
		return ErrQueueFull
	}
}

// DroppedCount returns the number of events dropped due to bounded queue backpressure in best_effort mode.
func (d *FanoutDispatcher) DroppedCount() uint64 {
	return d.dropped.Load()
}

// Close stops accepting new events, drains buffered best_effort events (bounded by ctx),
// and closes every configured sink.
func (d *FanoutDispatcher) Close(ctx context.Context) error {
	if ctx == nil {
		ctx = context.Background()
	}

	d.mu.Lock()
	if d.closed {
		d.mu.Unlock()
		return nil
	}
	d.closed = true
	if d.ch != nil {
		close(d.ch)
	}
	d.mu.Unlock()

	var errs []error
	if d.done != nil {
		select {
		case <-d.done:
		case <-ctx.Done():
			if d.workerCancel != nil {
				d.workerCancel()
			}
			errs = append(errs, fmt.Errorf("eventlog dispatcher drain canceled: %w", ctx.Err()))
		}
	}
	if d.workerCancel != nil {
		d.workerCancel()
	}

	for _, sink := range d.sinks {
		if err := sink.Close(ctx); err != nil {
			errs = append(errs, fmt.Errorf("close sink %q: %w", sink.Name(), err))
		}
	}
	return errors.Join(errs...)
}

func (d *FanoutDispatcher) runWorker() {
	defer close(d.done)
	for event := range d.ch {
		if d.workerCtx.Err() != nil {
			return
		}
		for _, sink := range d.sinks {
			if d.workerCtx.Err() != nil {
				return
			}
			if err := sink.Write(d.workerCtx, event); err != nil && d.onError != nil {
				d.onError(sink.Name(), event, err)
			}
		}
	}
}

func (d *FanoutDispatcher) writeAll(ctx context.Context, event Envelope) error {
	if ctx == nil {
		ctx = context.Background()
	}
	var errs []error
	for _, sink := range d.sinks {
		if err := sink.Write(ctx, event); err != nil {
			errs = append(errs, fmt.Errorf("sink %q write failed: %w", sink.Name(), err))
		}
	}
	return errors.Join(errs...)
}
