package eventlog_test

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sync"
	"testing"

	"github.com/nhooey/agentelegraph/internal/eventlog"
)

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
