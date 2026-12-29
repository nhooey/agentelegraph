package eventlog_test

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	natsserver "github.com/nats-io/nats-server/v2/server"
	"github.com/nats-io/nats.go"
	"github.com/nats-io/nats.go/jetstream"

	"github.com/nhooey/agentelegraph/internal/eventlog"
)

func startEmbeddedJetStream(t *testing.T) jetstream.JetStream {
	t.Helper()

	opts := &natsserver.Options{
		ServerName: "eventlog-test-nats",
		JetStream:  true,
		StoreDir:   t.TempDir(),
		DontListen: true,
		NoLog:      true,
		NoSigs:     true,
	}
	ns, err := natsserver.NewServer(opts)
	if err != nil {
		t.Fatalf("natsserver.NewServer: %v", err)
	}
	go ns.Start()
	if !ns.ReadyForConnections(5 * time.Second) {
		ns.Shutdown()
		t.Fatalf("embedded nats-server did not become ready")
	}

	nc, err := nats.Connect("", nats.InProcessServer(ns))
	if err != nil {
		ns.Shutdown()
		t.Fatalf("nats.Connect(InProcessServer): %v", err)
	}
	js, err := jetstream.New(nc)
	if err != nil {
		nc.Close()
		ns.Shutdown()
		t.Fatalf("jetstream.New: %v", err)
	}

	t.Cleanup(func() {
		nc.Close()
		ns.Shutdown()
		ns.WaitForShutdown()
	})

	return js
}

func readNDJSONLines(t *testing.T, r *bytes.Buffer) [][]byte {
	t.Helper()
	var lines [][]byte
	scanner := bufio.NewScanner(bytes.NewReader(r.Bytes()))
	scanner.Buffer(make([]byte, 0, 64*1024), 1024*1024)
	for scanner.Scan() {
		line := make([]byte, len(scanner.Bytes()))
		copy(line, scanner.Bytes())
		lines = append(lines, line)
	}
	if err := scanner.Err(); err != nil {
		t.Fatalf("scan NDJSON lines: %v", err)
	}
	return lines
}

func readAllFileSinkLines(t *testing.T, activePath string) [][]byte {
	t.Helper()
	dir := filepath.Dir(activePath)
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("ReadDir(%q): %v", dir, err)
	}
	var paths []string
	for _, e := range entries {
		if e.IsDir() || !strings.HasSuffix(e.Name(), ".ndjson") {
			continue
		}
		paths = append(paths, filepath.Join(dir, e.Name()))
	}
	slices.Sort(paths)

	var all [][]byte
	for _, p := range paths {
		raw, err := os.ReadFile(p)
		if err != nil {
			t.Fatalf("ReadFile(%q): %v", p, err)
		}
		all = append(all, readNDJSONLines(t, bytes.NewBuffer(raw))...)
	}
	return all
}

func readAllJetStreamMessages(t *testing.T, ctx context.Context, js jetstream.JetStream, streamName string) []jetstream.RawStreamMsg {
	t.Helper()
	stream, err := js.Stream(ctx, streamName)
	if err != nil {
		t.Fatalf("js.Stream(%q): %v", streamName, err)
	}
	info, err := stream.Info(ctx)
	if err != nil {
		t.Fatalf("stream.Info(%q): %v", streamName, err)
	}
	var msgs []jetstream.RawStreamMsg
	for seq := info.State.FirstSeq; seq <= info.State.LastSeq && info.State.Msgs > 0; seq++ {
		msg, err := stream.GetMsg(ctx, seq)
		if err != nil {
			if errors.Is(err, jetstream.ErrMsgNotFound) {
				continue
			}
			t.Fatalf("stream.GetMsg(%d): %v", seq, err)
		}
		msgs = append(msgs, *msg)
	}
	return msgs
}

func TestFileSinkPermissionsTighteningRotationAndRetention(t *testing.T) {
	t.Run("creates_0700_parent_dirs_and_0600_log_file", func(t *testing.T) {
		root := t.TempDir()
		nestedDir := filepath.Join(root, "level1", "level2")
		logPath := filepath.Join(nestedDir, "events.ndjson")

		sink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:      logPath,
			SyncWrite: true,
		})
		if err != nil {
			t.Fatalf("NewFileSink: %v", err)
		}
		t.Cleanup(func() { _ = sink.Close(context.Background()) })

		for _, dir := range []string{filepath.Join(root, "level1"), nestedDir} {
			info, err := os.Stat(dir)
			if err != nil {
				t.Fatalf("stat %q: %v", dir, err)
			}
			if got := info.Mode().Perm(); got != 0o700 {
				t.Errorf("dir %q perm = %04o, want 0700", dir, got)
			}
		}

		fileInfo, err := os.Stat(logPath)
		if err != nil {
			t.Fatalf("stat %q: %v", logPath, err)
		}
		if got := fileInfo.Mode().Perm(); got != 0o600 {
			t.Errorf("file %q perm = %04o, want 0600", logPath, got)
		}
	})

	t.Run("tightens_loose_preexisting_file_mode_to_0600", func(t *testing.T) {
		dir := t.TempDir()
		logPath := filepath.Join(dir, "events.ndjson")
		if err := os.WriteFile(logPath, nil, 0o644); err != nil {
			t.Fatalf("WriteFile: %v", err)
		}
		if err := os.Chmod(logPath, 0o644); err != nil {
			t.Fatalf("Chmod 0644: %v", err)
		}

		sink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{Path: logPath})
		if err != nil {
			t.Fatalf("NewFileSink: %v", err)
		}
		t.Cleanup(func() { _ = sink.Close(context.Background()) })

		info, err := os.Stat(logPath)
		if err != nil {
			t.Fatalf("stat %q: %v", logPath, err)
		}
		if got := info.Mode().Perm(); got != 0o600 {
			t.Fatalf("pre-existing file perm after open = %04o, want 0600", got)
		}
	})

	t.Run("preserves_0600_across_rotations_and_enforces_max_backups", func(t *testing.T) {
		dir := t.TempDir()
		logPath := filepath.Join(dir, "events.ndjson")
		now := time.Date(2026, 4, 1, 10, 0, 0, 0, time.UTC)

		sink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:         logPath,
			MaxSizeBytes: 350, // Forces rotation after every 1-2 NDJSON lines.
			MaxBackups:   2,
			SyncWrite:    true,
			Now: func() time.Time {
				now = now.Add(time.Second)
				return now
			},
		})
		if err != nil {
			t.Fatalf("NewFileSink: %v", err)
		}

		builder := eventlog.NewBuilder(eventlog.BuilderOptions{
			NodeID: "node-rot",
			Now:    func() time.Time { return now },
		})

		for i := range 8 {
			env, err := builder.SessionExited(eventlog.SessionExitedData{
				SessionID:    fmt.Sprintf("sess-%d", i),
				SessionEpoch: uint64(i + 1),
				Reason:       "graceful",
			})
			if err != nil {
				t.Fatalf("SessionExited(%d): %v", i, err)
			}
			if err := sink.Write(context.Background(), env); err != nil {
				t.Fatalf("Write(%d): %v", i, err)
			}
		}
		if err := sink.Close(context.Background()); err != nil {
			t.Fatalf("Close: %v", err)
		}

		entries, err := os.ReadDir(dir)
		if err != nil {
			t.Fatalf("ReadDir: %v", err)
		}
		var backups []string
		var activeFound bool
		for _, entry := range entries {
			info, err := entry.Info()
			if err != nil {
				t.Fatalf("entry.Info: %v", err)
			}
			if got := info.Mode().Perm(); got != 0o600 {
				t.Errorf("file %q perm = %04o, want 0600", entry.Name(), got)
			}
			if entry.Name() == "events.ndjson" {
				activeFound = true
			} else {
				backups = append(backups, entry.Name())
			}
		}
		if !activeFound {
			t.Fatalf("active events.ndjson missing after rotation")
		}
		if len(backups) != 2 {
			t.Fatalf("expected 2 retained backups (max_backups=2), got %d: %v", len(backups), backups)
		}
	})

	t.Run("enforces_max_backups_zero_and_max_age_pruning", func(t *testing.T) {
		dir := t.TempDir()
		logPath := filepath.Join(dir, "events.ndjson")
		curTime := time.Date(2026, 4, 10, 12, 0, 0, 0, time.UTC)

		// Pre-create an expired backup file older than MaxAge (24h).
		staleBackup := filepath.Join(dir, "events.20260401T000000.000000000Z.000001.ndjson")
		if err := os.WriteFile(staleBackup, []byte("{}\n"), 0o600); err != nil {
			t.Fatalf("create stale backup: %v", err)
		}
		staleTime := curTime.Add(-48 * time.Hour)
		if err := os.Chtimes(staleBackup, staleTime, staleTime); err != nil {
			t.Fatalf("Chtimes stale backup: %v", err)
		}

		sink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:         logPath,
			MaxSizeBytes: 250,
			MaxBackups:   5,
			MaxAge:       24 * time.Hour,
			Now:          func() time.Time { return curTime },
		})
		if err != nil {
			t.Fatalf("NewFileSink: %v", err)
		}
		builder := eventlog.NewBuilder(eventlog.BuilderOptions{NodeID: "node-age"})
		for i := range 3 {
			env, err := builder.SessionExited(eventlog.SessionExitedData{
				SessionID:    fmt.Sprintf("age-%d", i),
				SessionEpoch: 1,
				Reason:       "graceful",
			})
			if err != nil {
				t.Fatalf("SessionExited: %v", err)
			}
			if err := sink.Write(context.Background(), env); err != nil {
				t.Fatalf("Write: %v", err)
			}
		}
		_ = sink.Close(context.Background())

		if _, err := os.Stat(staleBackup); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("expected expired backup %q to be pruned, stat err = %v", staleBackup, err)
		}

		// Verify max_backups=0 keeps no backup files.
		dirZero := t.TempDir()
		logZero := filepath.Join(dirZero, "events.ndjson")
		sinkZero, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
			Path:         logZero,
			MaxSizeBytes: 250,
			MaxBackups:   0,
		})
		if err != nil {
			t.Fatalf("NewFileSink(max_backups=0): %v", err)
		}
		for i := range 4 {
			env, err := builder.SessionExited(eventlog.SessionExitedData{
				SessionID:    fmt.Sprintf("zero-%d", i),
				SessionEpoch: 1,
				Reason:       "graceful",
			})
			if err != nil {
				t.Fatalf("SessionExited: %v", err)
			}
			if err := sinkZero.Write(context.Background(), env); err != nil {
				t.Fatalf("Write: %v", err)
			}
		}
		_ = sinkZero.Close(context.Background())

		entries, err := os.ReadDir(dirZero)
		if err != nil {
			t.Fatalf("ReadDir(dirZero): %v", err)
		}
		if len(entries) != 1 || entries[0].Name() != "events.ndjson" {
			t.Fatalf("expected only active events.ndjson with max_backups=0, got %d entries", len(entries))
		}
	})
}

func TestStdoutSinkSingleLineNDJSONFraming(t *testing.T) {
	var buf bytes.Buffer
	sink := eventlog.NewStdoutSink(eventlog.StdoutSinkOptions{Writer: &buf})
	builder := eventlog.NewBuilder(eventlog.BuilderOptions{NodeID: "stdout-node"})

	const workers = 8
	const perWorker = 10
	var wg sync.WaitGroup
	wg.Add(workers)
	for w := range workers {
		go func(workerID int) {
			defer wg.Done()
			for i := range perWorker {
				env, err := builder.MessageSent(eventlog.MessageSentInput{
					MessageID:   int64(workerID*100 + i + 1),
					FromSession: fmt.Sprintf("sender-%d", workerID),
					ToSession:   "receiver",
					Body:        "line1\nline2\r\nline3",
				})
				if err != nil {
					t.Errorf("MessageSent: %v", err)
					return
				}
				if err := sink.Write(context.Background(), env); err != nil {
					t.Errorf("StdoutSink.Write: %v", err)
					return
				}
			}
		}(w)
	}
	wg.Wait()

	if err := sink.Close(context.Background()); err != nil {
		t.Fatalf("StdoutSink.Close: %v", err)
	}
	if err := sink.Write(context.Background(), eventlog.Envelope{}); !errors.Is(err, eventlog.ErrSinkClosed) {
		t.Fatalf("expected ErrSinkClosed after Close, got %v", err)
	}

	lines := readNDJSONLines(t, &buf)
	if len(lines) != workers*perWorker {
		t.Fatalf("expected %d NDJSON lines, got %d", workers*perWorker, len(lines))
	}
	for idx, line := range lines {
		if bytes.ContainsAny(line, "\r\n") {
			t.Errorf("line %d contains embedded newline", idx)
		}
		var env eventlog.Envelope
		if err := json.Unmarshal(line, &env); err != nil {
			t.Errorf("line %d is not valid single-line JSON Envelope: %v", idx, err)
		}
	}
}

func TestNATSSinkEmbeddedJetStreamPublishAndDedup(t *testing.T) {
	js := startEmbeddedJetStream(t)
	ctx := context.Background()

	sink, err := eventlog.NewNATSSink(ctx, eventlog.NATSSinkOptions{
		JS:       js,
		Stream:   eventlog.DefaultNATSStream,
		MaxAge:   24 * time.Hour,
		MaxBytes: 16 * 1024 * 1024,
	})
	if err != nil {
		t.Fatalf("NewNATSSink: %v", err)
	}
	t.Cleanup(func() { _ = sink.Close(ctx) })

	stream, err := js.Stream(ctx, eventlog.DefaultNATSStream)
	if err != nil {
		t.Fatalf("js.Stream(%q): %v", eventlog.DefaultNATSStream, err)
	}
	info, err := stream.Info(ctx)
	if err != nil {
		t.Fatalf("stream.Info: %v", err)
	}
	if info.Config.MaxAge != 24*time.Hour || info.Config.MaxBytes != 16*1024*1024 {
		t.Fatalf("unexpected stream retention config: max_age=%v max_bytes=%d", info.Config.MaxAge, info.Config.MaxBytes)
	}

	builder := eventlog.NewBuilder(eventlog.BuilderOptions{
		NodeID: "macbook-1",
		Now:    func() time.Time { return time.Date(2026, 4, 2, 12, 0, 0, 0, time.UTC) },
		Rand:   fixedReader{b: 0x33},
	})
	env, err := builder.MessageSent(eventlog.MessageSentInput{
		MessageID:   77,
		FromSession: "codex-1",
		ToSession:   "claude-1",
		Body:        "hello jetstream",
	})
	if err != nil {
		t.Fatalf("MessageSent: %v", err)
	}

	// Publish the same envelope twice to verify MsgID deduplication.
	if err := sink.Write(ctx, env); err != nil {
		t.Fatalf("NATSSink.Write #1: %v", err)
	}
	if err := sink.Write(ctx, env); err != nil {
		t.Fatalf("NATSSink.Write #2 (duplicate): %v", err)
	}

	msgs := readAllJetStreamMessages(t, ctx, js, eventlog.DefaultNATSStream)
	if len(msgs) != 1 {
		t.Fatalf("expected 1 deduplicated message in AG_EVENTS, got %d", len(msgs))
	}
	wantSubj := "ag.events.macbook-1.message.sent.v1"
	if msgs[0].Subject != wantSubj {
		t.Errorf("JetStream subject = %q, want %q", msgs[0].Subject, wantSubj)
	}

	var decoded eventlog.Envelope
	if err := json.Unmarshal(msgs[0].Data, &decoded); err != nil {
		t.Fatalf("unmarshal JetStream payload: %v", err)
	}
	if decoded.ID != env.ID {
		t.Errorf("decoded event ID = %q, want %q", decoded.ID, env.ID)
	}
}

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

// replayNDJSONStreams is a pure, stateless consumer replay function that ingests
// raw NDJSON lines from arbitrarily ordered and duplicated multi-node streams,
// deduplicates strictly by UUIDv7 id, and orders by explicit RFC 3339 nanosecond UTC time
// (with UUIDv7 id as deterministic tie-breaker).
func replayNDJSONStreams(t *testing.T, streams ...[][]byte) []eventlog.Envelope {
	t.Helper()
	byID := make(map[string]eventlog.Envelope)
	for _, stream := range streams {
		for _, line := range stream {
			var env eventlog.Envelope
			if err := json.Unmarshal(line, &env); err != nil {
				t.Fatalf("unmarshal replay line: %v", err)
			}
			if existing, exists := byID[env.ID]; exists {
				if existing.Time != env.Time || existing.Type != env.Type || string(existing.Data) != string(env.Data) {
					t.Fatalf("conflicting duplicate for UUIDv7 %s", env.ID)
				}
				continue
			}
			byID[env.ID] = env
		}
	}

	timeline := make([]eventlog.Envelope, 0, len(byID))
	for _, env := range byID {
		timeline = append(timeline, env)
	}
	slices.SortFunc(timeline, func(a, b eventlog.Envelope) int {
		ta, errA := time.Parse(time.RFC3339Nano, a.Time)
		tb, errB := time.Parse(time.RFC3339Nano, b.Time)
		if errA != nil || errB != nil {
			t.Fatalf("parse RFC3339Nano times (%q, %q): %v, %v", a.Time, b.Time, errA, errB)
		}
		if !ta.Equal(tb) {
			if ta.Before(tb) {
				return -1
			}
			return 1
		}
		return strings.Compare(a.ID, b.ID)
	})
	return timeline
}

func TestOutOfOrderMultiNodeReplayIdempotency(t *testing.T) {
	base := time.Date(2026, 4, 4, 8, 0, 0, 0, time.UTC)

	emitNodeStream := func(nodeID string, offsets []time.Duration) [][]byte {
		var buf bytes.Buffer
		sink := eventlog.NewStdoutSink(eventlog.StdoutSinkOptions{Writer: &buf})
		for idx, off := range offsets {
			ts := base.Add(off)
			b := eventlog.NewBuilder(eventlog.BuilderOptions{
				NodeID: nodeID,
				Now:    func() time.Time { return ts },
			})
			env, err := b.MessageSent(eventlog.MessageSentInput{
				MessageID:   int64(idx + 1),
				FromSession: nodeID + "-sender",
				ToSession:   "peer-receiver",
				Body:        fmt.Sprintf("event from %s at %v", nodeID, off),
			})
			if err != nil {
				t.Fatalf("MessageSent(%s, %d): %v", nodeID, idx, err)
			}
			if err := sink.Write(context.Background(), env); err != nil {
				t.Fatalf("Write(%s, %d): %v", nodeID, idx, err)
			}
		}
		return readNDJSONLines(t, &buf)
	}

	// Simulate 3 independently sleeping nodes waking up at staggered, interleaved instants.
	nodeA := emitNodeStream("node-laptop", []time.Duration{
		10 * time.Millisecond,
		2*time.Hour + 500*time.Nanosecond,
		4*time.Hour + 15*time.Millisecond,
	})
	nodeB := emitNodeStream("node-desktop", []time.Duration{
		5 * time.Millisecond,
		2*time.Hour + 500*time.Nanosecond, // Exact nanosecond tie with nodeA!
		3*time.Hour + 1*time.Millisecond,
	})
	nodeC := emitNodeStream("node-server", []time.Duration{
		1*time.Hour + 250*time.Microsecond,
		5 * time.Hour,
	})

	// Reverse a copy of a stream to simulate out-of-order ingestion.
	reverse := func(in [][]byte) [][]byte {
		out := slices.Clone(in)
		slices.Reverse(out)
		return out
	}

	// Replay under 4 distinct arrival orderings with heavy duplicate injection.
	canonical := replayNDJSONStreams(t, nodeA, nodeB, nodeC)
	perm1 := replayNDJSONStreams(t, nodeC, nodeB, nodeA, nodeA)
	perm2 := replayNDJSONStreams(t, reverse(nodeB), reverse(nodeC), reverse(nodeA), nodeB, nodeC)

	interleaved := [][]byte{
		nodeC[1], nodeA[2], nodeB[0], nodeA[0], nodeC[0],
		nodeB[2], nodeA[1], nodeB[1], nodeA[1], nodeC[1],
	}
	perm3 := replayNDJSONStreams(t, interleaved)

	if len(canonical) != 8 {
		t.Fatalf("expected 8 deduplicated events, got %d", len(canonical))
	}

	for name, got := range map[string][]eventlog.Envelope{
		"reversed_with_dups":    perm1,
		"all_reversed_and_dups": perm2,
		"interleaved_with_dups": perm3,
	} {
		if len(got) != len(canonical) {
			t.Fatalf("%s length = %d, want %d", name, len(got), len(canonical))
		}
		for i := range canonical {
			if got[i].ID != canonical[i].ID || got[i].Time != canonical[i].Time || string(got[i].Data) != string(canonical[i].Data) {
				t.Fatalf("%s mismatch at index %d: got (%s, %s), want (%s, %s)",
					name, i, got[i].ID, got[i].Time, canonical[i].ID, canonical[i].Time)
			}
		}
	}
}

func TestSecretCanaryZeroLeakageAcrossAll19EventsAnd3Sinks(t *testing.T) {
	// Distinct high-entropy sentinel secrets placed in adjacent credential/config structs
	// and in raw bodies/notes under default include_body=false.
	const (
		canarySessionSecret = "CANARY_SESSION_SECRET_9f8e7d6c5b4a"
		canaryAdminToken    = "CANARY_ADMIN_TOKEN_1a2b3c4d5e6f"
		canaryPeerToken     = "CANARY_PEER_TOKEN_fedcba987654"
		canaryBearerToken   = "CANARY_BEARER_TOKEN_0192837465ab"
		canaryNATSCreds     = "CANARY_NATS_CREDS_nkey_SUAEXAMPLE"
		canaryTSAuthKey     = "CANARY_TS_AUTHKEY_tskey-auth-k123456"
		canaryBodySecret    = "CANARY_RAW_BODY_SECRET_do_not_emit_default"
		canaryNoteSecret    = "CANARY_RAW_NOTE_SECRET_do_not_emit_default"
	)

	sentinels := []string{
		canarySessionSecret,
		canaryAdminToken,
		canaryPeerToken,
		canaryBearerToken,
		canaryNATSCreds,
		canaryTSAuthKey,
		canaryBodySecret,
		canaryNoteSecret,
	}

	// Simulated domain carrier structs containing adjacent credentials/config alongside
	// the non-secret fields projected into eventlog constructors.
	type taintedDomainContext struct {
		SessionSecret    string
		AdminToken       string
		PeerToken        string
		BearerToken      string
		NATSCreds        string
		TailscaleAuthKey string
		RawBody          string
		RawNote          string
	}
	tainted := taintedDomainContext{
		SessionSecret:    canarySessionSecret,
		AdminToken:       canaryAdminToken,
		PeerToken:        canaryPeerToken,
		BearerToken:      canaryBearerToken,
		NATSCreds:        canaryNATSCreds,
		TailscaleAuthKey: canaryTSAuthKey,
		RawBody:          canaryBodySecret,
		RawNote:          canaryNoteSecret,
	}

	catalog, err := eventlog.LoadEmbeddedSchemaCatalog()
	if err != nil {
		t.Fatalf("LoadEmbeddedSchemaCatalog: %v", err)
	}

	ctx := context.Background()
	js := startEmbeddedJetStream(t)

	filePath := filepath.Join(t.TempDir(), "canary", "events.ndjson")
	fileSink, err := eventlog.NewFileSink(eventlog.FileSinkOptions{
		Path:      filePath,
		SyncWrite: true,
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

	disp, err := eventlog.NewFanoutDispatcher(eventlog.FanoutOptions{
		Durability: eventlog.DurabilitySyncFile,
		Sinks:      []eventlog.Sink{fileSink, stdoutSink, natsSink},
	})
	if err != nil {
		t.Fatalf("NewFanoutDispatcher: %v", err)
	}

	// Build all 19 events with IncludeBody=false from inputs carrying the tainted context.
	b := eventlog.NewBuilder(eventlog.BuilderOptions{
		NodeID:      "canary-node",
		IncludeBody: false,
	})

	events := make([]eventlog.Envelope, 0, 19)
	add := func(env eventlog.Envelope, err error) {
		t.Helper()
		if err != nil {
			t.Fatalf("build canary event: %v", err)
		}
		events = append(events, env)
	}

	add(b.SessionRegistered(eventlog.SessionRegisteredData{
		SessionID: "sess-1", Vendor: "codex", Workspace: "/repo", Mode: "listen", SessionEpoch: 1,
	}))
	add(b.SessionSuperseded(eventlog.SessionSupersededData{
		SessionID: "sess-1", PreviousEpoch: 1, NewEpoch: 2, Reason: "taken_over", Vendor: "codex", Workspace: "/repo", Mode: "listen",
	}))
	add(b.SessionExited(eventlog.SessionExitedData{
		SessionID: "sess-1", SessionEpoch: 2, Reason: "graceful",
	}))
	add(b.SessionPruned(eventlog.SessionPrunedData{
		SessionID: "sess-2", SessionEpoch: 1, TTLSeconds: 3600, IdleMs: 3600500,
	}))
	add(b.MessageSent(eventlog.MessageSentInput{
		MessageID: 1, FromSession: "sess-1", ToSession: "sess-2", RequireAck: true, Body: tainted.RawBody,
	}))
	add(b.MessageDelivered(eventlog.MessageDeliveredData{
		MessageID: 1, FromSession: "sess-1", ToSession: "sess-2", DeliveryAttempt: 1, RequireAck: true,
	}))
	add(b.MessageRedelivered(eventlog.MessageRedeliveredData{
		MessageID: 1, FromSession: "sess-1", ToSession: "sess-2", DeliveryAttempt: 2, Reason: "ack_timeout",
	}))
	add(b.MessageRevoked(eventlog.MessageRevokedData{
		MessageID: 2, FromSession: "sess-1", ToSession: "sess-2", PreviousState: "pending",
	}))
	add(b.AckUpdated(eventlog.AckUpdatedInput{
		MessageID: 1, FromSession: "sess-1", ToSession: "sess-2", PreviousAckState: "unacked", AckState: "accepted", Note: strPtr(tainted.RawNote),
	}))
	add(b.AlertUnreadTimeout(eventlog.AlertUnreadTimeoutData{
		MessageID: 3, FromSession: "sess-1", ToSession: "sess-2", NotifyAfterSeconds: 300, AgeMs: 301000,
	}))
	add(b.AlertAckExpiry(eventlog.AlertAckExpiryData{
		MessageID: 1, FromSession: "sess-1", ToSession: "sess-2", AckState: "accepted", AckTimeoutSeconds: 60, DeliveryAttempt: 1, RedeliveryEligible: true,
	}))
	add(b.AwarenessOutboundSurfaced(eventlog.AwarenessOutboundSurfacedData{
		CallerSession: "sess-1", PendingCount: 1, SurfacedMessageIDs: []int64{3}, OldestAgeMs: 60000,
	}))
	add(b.AwarenessOutboundResolved(eventlog.AwarenessOutboundResolvedData{
		CallerSession: "sess-1", MessageID: 3, ToSession: "sess-2", Resolution: "delivered",
	}))
	add(b.PolicyDenied(eventlog.PolicyDeniedData{
		Action: "send", FromSession: "sess-1", TargetKind: "session", ReasonCode: "policy_denied", DeniedCount: 1,
	}))
	add(b.FederationEnqueued(eventlog.FederationEnqueuedInput{
		OriginNode: "node-a", TargetNode: "node-b", FromSession: "s1@node-a", ToSession: "s2@node-b", RemoteMessageID: "r-1", Body: tainted.RawBody,
	}))
	add(b.FederationRelayed(eventlog.FederationRelayedInput{
		OriginNode: "node-a", RelayNode: "relay-1", TargetNode: "node-b", FromSession: "s1@node-a", ToSession: "s2@node-b", RemoteMessageID: "r-1", Attempt: 1, Body: tainted.RawBody,
	}))
	add(b.FederationIngested(eventlog.FederationIngestedInput{
		OriginNode: "node-a", TargetNode: "node-b", FromSession: "s1@node-a", ToSession: "s2@node-b", RemoteMessageID: "r-1", LocalMessageID: 10, Body: tainted.RawBody,
	}))
	add(b.FederationDeadLettered(eventlog.FederationDeadLetteredInput{
		OriginNode: "node-a", TargetNode: "node-b", FromSession: "s1@node-a", ToSession: "s2@node-b", RemoteMessageID: "r-2", Attempts: 3, ReasonCode: "max_attempts_exceeded", Body: tainted.RawBody,
	}))
	add(b.FederationPeerRejected(eventlog.FederationPeerRejectedData{
		PeerNode: "node-x", Direction: "inbound", ReasonCode: "authentication_failed",
	}))

	// Keep tainted referenced so adjacent credential fields stay live in scope.
	if tainted.SessionSecret == "" || tainted.AdminToken == "" || tainted.PeerToken == "" ||
		tainted.BearerToken == "" || tainted.NATSCreds == "" || tainted.TailscaleAuthKey == "" {
		t.Fatalf("sentinel fixtures must be non-empty")
	}

	if len(events) != 19 {
		t.Fatalf("expected 19 canary events, got %d", len(events))
	}

	for _, env := range events {
		if err := disp.Dispatch(ctx, env); err != nil {
			t.Fatalf("Dispatch(%s): %v", env.Type, err)
		}
	}
	if err := disp.Close(ctx); err != nil {
		t.Fatalf("Close: %v", err)
	}

	assertNoCanaryLeak := func(sinkName string, lines [][]byte) {
		t.Helper()
		if len(lines) != 19 {
			t.Fatalf("%s emitted %d lines, want 19", sinkName, len(lines))
		}
		for idx, line := range lines {
			for _, secret := range sentinels {
				if bytes.Contains(line, []byte(secret)) {
					t.Errorf("%s line %d leaked sentinel secret %q", sinkName, idx, secret)
				}
			}
			var env eventlog.Envelope
			if err := json.Unmarshal(line, &env); err != nil {
				t.Errorf("%s line %d unmarshal failed: %v", sinkName, idx, err)
				continue
			}
			if err := catalog.ValidateEnvelope(env); err != nil {
				t.Errorf("%s line %d failed schema validation: %v", sinkName, idx, err)
			}
		}
	}

	assertNoCanaryLeak("file", readAllFileSinkLines(t, filePath))
	assertNoCanaryLeak("stdout", readNDJSONLines(t, &stdoutBuf))

	jsMsgs := readAllJetStreamMessages(t, ctx, js, eventlog.DefaultNATSStream)
	jsLines := make([][]byte, 0, len(jsMsgs))
	for _, msg := range jsMsgs {
		jsLines = append(jsLines, msg.Data)
	}
	assertNoCanaryLeak("nats", jsLines)
}
