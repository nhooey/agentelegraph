package eventlog

import (
	"context"
	"fmt"
	"io"
	"os"
	"sync"
)

// StdoutSinkOptions configures the single-line NDJSON stdout sink.
type StdoutSinkOptions struct {
	// Writer receives single-line NDJSON records (nil defaults to os.Stdout).
	Writer io.Writer
}

// StdoutSink writes compact single-line CloudEvents 1.0 NDJSON records to an io.Writer
// (defaulting to os.Stdout) serialized under a mutex to prevent line interleaving.
type StdoutSink struct {
	mu     sync.Mutex
	w      io.Writer
	closed bool
}

// NewStdoutSink creates a StdoutSink writing to opts.Writer (or os.Stdout when nil).
func NewStdoutSink(opts StdoutSinkOptions) *StdoutSink {
	w := opts.Writer
	if w == nil {
		w = os.Stdout
	}
	return &StdoutSink{w: w}
}

// Name returns the canonical sink identifier.
func (*StdoutSink) Name() string { return "stdout" }

// Write serializes event as a single compact NDJSON line and writes it atomically under a mutex.
func (s *StdoutSink) Write(ctx context.Context, event Envelope) error {
	if ctx != nil {
		if err := ctx.Err(); err != nil {
			return err
		}
	}

	raw, err := event.MarshalNDJSON()
	if err != nil {
		return err
	}
	line := make([]byte, len(raw)+1)
	copy(line, raw)
	line[len(raw)] = '\n'

	s.mu.Lock()
	defer s.mu.Unlock()

	if s.closed {
		return ErrSinkClosed
	}
	if _, err := s.w.Write(line); err != nil {
		return fmt.Errorf("write event to stdout sink: %w", err)
	}
	return nil
}

// Close marks the sink closed without closing the underlying writer (e.g. os.Stdout).
func (s *StdoutSink) Close(_ context.Context) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.closed = true
	return nil
}
