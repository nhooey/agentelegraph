package eventlog_test

import (
	"context"
	"encoding/json"
	"errors"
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
