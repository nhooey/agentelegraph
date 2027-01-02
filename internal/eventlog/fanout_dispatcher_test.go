package eventlog_test

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/eventlog"
)

type blockingSink struct {
	name    string
	gate    chan struct{}
	written chan eventlog.Envelope
	err     error
}

func (b *blockingSink) Name() string { return b.name }

func (b *blockingSink) Write(_ context.Context, env eventlog.Envelope) error {
	if b.gate != nil {
		<-b.gate
	}
	if b.err != nil {
		return b.err
	}
	if b.written != nil {
		b.written <- env
	}
	return nil
}

func (*blockingSink) Close(context.Context) error { return nil }

func TestFanoutDispatcherBestEffortBackpressureAndSyncFile(t *testing.T) {
	t.Run("best_effort_non_blocking_backpressure_and_drain", func(t *testing.T) {
		gate := make(chan struct{})
		written := make(chan eventlog.Envelope, 16)
		slow := &blockingSink{name: "slow", gate: gate, written: written}

		disp, err := eventlog.NewFanoutDispatcher(eventlog.FanoutOptions{
			Durability: eventlog.DurabilityBestEffort,
			BufferSize: 2,
			Sinks:      []eventlog.Sink{slow},
		})
		if err != nil {
			t.Fatalf("NewFanoutDispatcher: %v", err)
		}

		builder := eventlog.NewBuilder(eventlog.BuilderOptions{NodeID: "bp-node"})
		var droppedErrs int
		for i := range 10 {
			env, err := builder.SessionExited(eventlog.SessionExitedData{
				SessionID:    fmt.Sprintf("s-%d", i),
				SessionEpoch: 1,
				Reason:       "graceful",
			})
			if err != nil {
				t.Fatalf("SessionExited: %v", err)
			}
			if err := disp.Dispatch(context.Background(), env); errors.Is(err, eventlog.ErrQueueFull) {
				droppedErrs++
			} else if err != nil {
				t.Fatalf("unexpected Dispatch error: %v", err)
			}
		}

		if droppedErrs == 0 || disp.DroppedCount() != uint64(droppedErrs) {
			t.Fatalf("expected non-zero bounded drops matching counter: droppedErrs=%d counter=%d", droppedErrs, disp.DroppedCount())
		}

		close(gate)
		if err := disp.Close(context.Background()); err != nil {
			t.Fatalf("Close: %v", err)
		}
		if got := len(written); got != 10-droppedErrs {
			t.Fatalf("expected %d drained events, got %d", 10-droppedErrs, got)
		}
		if err := disp.Dispatch(context.Background(), eventlog.Envelope{}); !errors.Is(err, eventlog.ErrDispatcherClosed) {
			t.Fatalf("expected ErrDispatcherClosed after Close, got %v", err)
		}
	})

	t.Run("sync_file_propagates_sink_errors", func(t *testing.T) {
		sentinelErr := errors.New("disk full")
		failing := &blockingSink{name: "failing", err: sentinelErr}

		disp, err := eventlog.NewFanoutDispatcher(eventlog.FanoutOptions{
			Durability: eventlog.DurabilitySyncFile,
			Sinks:      []eventlog.Sink{failing},
		})
		if err != nil {
			t.Fatalf("NewFanoutDispatcher: %v", err)
		}
		t.Cleanup(func() { _ = disp.Close(context.Background()) })

		err = disp.Dispatch(context.Background(), eventlog.Envelope{ID: "test"})
		if !errors.Is(err, sentinelErr) {
			t.Fatalf("expected error wrapping %v, got %v", sentinelErr, err)
		}
	})
}

func TestAllThreeSinksEndToEndSchemaValidation(t *testing.T) {
	catalog, err := eventlog.LoadEmbeddedSchemaCatalog()
	if err != nil {
		t.Fatalf("LoadEmbeddedSchemaCatalog: %v", err)
	}

	for _, durability := range []eventlog.Durability{eventlog.DurabilityBestEffort, eventlog.DurabilitySyncFile} {
		t.Run(string(durability), func(t *testing.T) {
			ctx := context.Background()
			js := startEmbeddedJetStream(t)

			filePath := filepath.Join(t.TempDir(), "events", "events.ndjson")
			fileSink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
				Path:         filePath,
				MaxSizeBytes: 1500, // Exercise rotation during the 19-event fanout.
				MaxBackups:   10,
				SyncWrite:    durability == eventlog.DurabilitySyncFile,
			})
			if err != nil {
				t.Fatalf("NewFileSink: %v", err)
			}

			var stdoutBuf bytes.Buffer
			stdoutSink := eventlog.NewStdoutSink(eventlog.StdoutSinkOptions{Writer: &stdoutBuf})

			natsSink, err := eventlog.NewNATSSink(ctx, eventlog.NATSSinkOptions{
				JS:     js,
				Stream: eventlog.DefaultNATSStream,
			})
			if err != nil {
				t.Fatalf("NewNATSSink: %v", err)
			}

			var asyncErrs []error
			var asyncMu sync.Mutex
			disp, err := eventlog.NewFanoutDispatcher(eventlog.FanoutOptions{
				Durability: durability,
				BufferSize: 64,
				Sinks:      []eventlog.Sink{fileSink, stdoutSink, natsSink},
				OnError: func(sinkName string, _ eventlog.Envelope, err error) {
					asyncMu.Lock()
					asyncErrs = append(asyncErrs, fmt.Errorf("%s: %w", sinkName, err))
					asyncMu.Unlock()
				},
			})
			if err != nil {
				t.Fatalf("NewFanoutDispatcher: %v", err)
			}

			now := time.Date(2026, 4, 3, 15, 0, 0, 0, time.UTC)
			builder := eventlog.NewBuilder(eventlog.BuilderOptions{
				NodeID:      "e2e-node",
				IncludeBody: false,
				Now: func() time.Time {
					now = now.Add(time.Millisecond)
					return now
				},
			})
			samples := buildAllSampleEnvelopes(t, builder)

			for _, spec := range eventlog.AllEventSpecs() {
				if err := disp.Dispatch(ctx, samples[spec.ShortName]); err != nil {
					t.Fatalf("Dispatch(%s): %v", spec.ShortName, err)
				}
			}
			if err := disp.Close(ctx); err != nil {
				t.Fatalf("Close: %v", err)
			}
			if len(asyncErrs) > 0 {
				t.Fatalf("unexpected async sink errors: %v", asyncErrs)
			}

			validateStream := func(sinkName string, lines [][]byte) {
				t.Helper()
				if len(lines) != 19 {
					t.Fatalf("%s emitted %d lines, want 19", sinkName, len(lines))
				}
				seenTypes := make(map[string]struct{}, 19)
				for idx, line := range lines {
					if bytes.ContainsAny(line, "\r\n") {
						t.Errorf("%s line %d contains embedded newline", sinkName, idx)
					}
					var env eventlog.Envelope
					if err := json.Unmarshal(line, &env); err != nil {
						t.Errorf("%s line %d invalid JSON: %v", sinkName, idx, err)
						continue
					}
					if err := catalog.ValidateEnvelope(env); err != nil {
						t.Errorf("%s line %d (%s) failed schema validation: %v", sinkName, idx, env.Type, err)
					}
					seenTypes[env.Type] = struct{}{}
				}
				if len(seenTypes) != 19 {
					t.Errorf("%s saw %d distinct event types, want 19", sinkName, len(seenTypes))
				}
			}

			validateStream("file", readAllFileSinkLines(t, filePath))
			validateStream("stdout", readNDJSONLines(t, &stdoutBuf))

			jsMsgs := readAllJetStreamMessages(t, ctx, js, eventlog.DefaultNATSStream)
			jsLines := make([][]byte, 0, len(jsMsgs))
			for _, msg := range jsMsgs {
				jsLines = append(jsLines, msg.Data)
			}
			validateStream("nats", jsLines)
		})
	}
}
