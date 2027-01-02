package eventlog_test

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/eventlog"
)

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
		canaryTSAuthKey     = "CANARY_TS_AUTHKEY_example-k123456"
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
