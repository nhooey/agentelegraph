package natsfed_test

import (
	"context"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/natsfed"
	"github.com/nhooey/agentelegraph/internal/server"
	"github.com/nhooey/agentelegraph/internal/storage"
)

func reserveFreePort(t *testing.T) int {
	t.Helper()
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("reserve free TCP port: %v", err)
	}
	port := ln.Addr().(*net.TCPAddr).Port
	_ = ln.Close()
	return port
}

func strPtr(s string) *string { return &s }
func boolPtr(b bool) *bool    { return &b }
func int64Ptr(v int64) *int64 { return &v }

type recordingSink struct {
	mu     sync.Mutex
	events []eventlog.Envelope
}

func (s *recordingSink) Name() string { return "recording" }
func (s *recordingSink) Write(_ context.Context, env eventlog.Envelope) error {
	s.mu.Lock()
	s.events = append(s.events, env)
	s.mu.Unlock()
	return nil
}
func (s *recordingSink) Close(_ context.Context) error { return nil }
func (s *recordingSink) countType(t eventlog.EventType) int {
	return len(s.eventsOfType(t))
}

func (s *recordingSink) eventsOfType(t eventlog.EventType) []eventlog.Envelope {
	spec, ok := eventlog.LookupSpec(t)
	if !ok {
		return nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	var out []eventlog.Envelope
	for _, e := range s.events {
		if e.Type == spec.CloudEventsType {
			out = append(out, e)
		}
	}
	return out
}

type recordingWakeExecutor struct {
	mu    sync.Mutex
	calls []broker.WakeRequest
}

func (w *recordingWakeExecutor) Execute(_ context.Context, req broker.WakeRequest) broker.WakeExecutionOutcome {
	w.mu.Lock()
	w.calls = append(w.calls, req)
	w.mu.Unlock()
	code := 0
	return broker.WakeExecutionOutcome{ExitCode: &code}
}

func (w *recordingWakeExecutor) count() int {
	w.mu.Lock()
	defer w.mu.Unlock()
	return len(w.calls)
}

type testNode struct {
	id         string
	leafPort   int
	storeDir   string
	cfg        config.AppConfig
	store      storage.BrokerStore
	svc        *broker.BrokerService
	engine     *natsfed.Engine
	sink       *recordingSink
	wakeExec   *recordingWakeExecutor
	cancelRun  context.CancelFunc
	cleanupFns []func()
}

func (n *testNode) close(t *testing.T) {
	t.Helper()
	if n.cancelRun != nil {
		n.cancelRun()
	}
	if n.engine != nil {
		_ = n.engine.Close(context.Background())
	}
	if n.svc != nil {
		_ = n.svc.Shutdown(context.Background())
	}
	for i := len(n.cleanupFns) - 1; i >= 0; i-- {
		n.cleanupFns[i]()
	}
}

func startTestNode(
	t *testing.T,
	nodeID string,
	mode config.FederationMode,
	leafPort int,
	storeDir string,
	peers map[string]config.FederationPeerConfig,
	secrets map[string]string,
	policy core.PolicyConfig,
	staticIDs map[core.SessionId]broker.ResolvedStaticIdentity,
	customStore storage.BrokerStore,
) *testNode {
	t.Helper()
	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults: %v", err)
	}
	cfg := eff.Config
	cfg.Node.ID = strPtr(nodeID)
	cfg.Federation.Mode = mode
	cfg.Federation.Peers = peers
	cfg.Federation.NATS.LeafPort = uint16(leafPort)
	cfg.Federation.NATS.StoreDir = storeDir
	cfg.Policy = policy

	sink := &recordingSink{}
	disp, err := eventlog.NewFanoutDispatcher(eventlog.FanoutOptions{
		Durability: eventlog.DurabilitySyncFile,
		Sinks:      []eventlog.Sink{sink},
	})
	if err != nil {
		t.Fatalf("NewFanoutDispatcher: %v", err)
	}

	eng, err := natsfed.New(natsfed.EngineOptions{
		Config:                cfg,
		LeafHost:              "127.0.0.1",
		LeafPortOverride:      &leafPort,
		LeafReconnectInterval: 25 * time.Millisecond,
		ReadEnv: func(k string) (string, bool) {
			v, ok := secrets[k]
			return v, ok
		},
	})
	if err != nil {
		t.Fatalf("natsfed.New(%s): %v", nodeID, err)
	}

	st := customStore
	if st == nil {
		st = storage.NewInMemoryStore()
	}
	wakeExec := &recordingWakeExecutor{}
	bopts := broker.DefaultBrokerOptions()
	bopts.NodeID = nodeID
	bopts.Policy = policy
	bopts.StaticIdentities = staticIDs
	bopts.EventDispatcher = disp
	bopts.WakeExecutor = wakeExec
	bopts.Federation = eng
	svc := broker.NewBrokerService(st, bopts)

	runCtx, cancelRun := context.WithCancel(context.Background())
	eng.Start(runCtx, svc)

	return &testNode{
		id:        nodeID,
		leafPort:  leafPort,
		storeDir:  storeDir,
		cfg:       cfg,
		store:     st,
		svc:       svc,
		engine:    eng,
		sink:      sink,
		wakeExec:  wakeExec,
		cancelRun: cancelRun,
	}
}

func waitUntil(t *testing.T, timeout time.Duration, desc string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("timed out after %v waiting for %s", timeout, desc)
}

func registerSession(t *testing.T, svc *broker.BrokerService, id string) (string, string) {
	t.Helper()
	res, err := svc.Register(context.Background(), broker.RegisterParams{
		SessionID: strPtr(id),
		Vendor:    "codex",
		Workspace: "/tmp/ws",
	}, nil, nil)
	if err != nil {
		t.Fatalf("Register(%s): %v", id, err)
	}
	return res.Data.Session.SessionID.String(), res.Data.SessionSecret
}

func TestSingleHostZeroPortIsolation(t *testing.T) {
	eff, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatalf("LoadShippedDefaults: %v", err)
	}
	cfg := eff.Config
	storeDir := filepath.Join(t.TempDir(), "must-not-exist-nats")
	cfg.Federation.NATS.StoreDir = storeDir

	if natsfed.NeedsNATS(cfg) {
		t.Fatalf("expected NeedsNATS=false when both federation and event_log.sinks.nats are disabled")
	}

	eng, err := natsfed.New(natsfed.EngineOptions{Config: cfg})
	if err != nil {
		t.Fatalf("natsfed.New disabled: %v", err)
	}
	defer func() { _ = eng.Close(context.Background()) }()

	if eng.Server() != nil || eng.NATSConn() != nil || eng.JetStream() != nil || eng.LeafAddr() != "" {
		t.Fatalf("disabled engine must not start nats-server or bind ports")
	}
	if _, statErr := os.Stat(storeDir); !os.IsNotExist(statErr) {
		t.Fatalf("disabled engine must not create JetStream store_dir, stat err=%v", statErr)
	}
	st := eng.Status()
	if st.Enabled || st.NATS.Running || st.Mode != config.FederationModeDisabled {
		t.Fatalf("unexpected disabled status: %+v", st)
	}

	// Now enable ONLY event_log.sinks.nats (federation remains disabled):
	// embedded NATS starts with zero TCP ports and provisions AG_EVENTS.
	cfg.EventLog.Enabled = true
	cfg.EventLog.Sinks.NATS.Enabled = true
	evStoreDir := filepath.Join(t.TempDir(), "ag-events-nats")
	cfg.Federation.NATS.StoreDir = evStoreDir

	if !natsfed.NeedsNATS(cfg) {
		t.Fatalf("expected NeedsNATS=true when event_log.sinks.nats.enabled=true")
	}
	evEng, err := natsfed.New(natsfed.EngineOptions{Config: cfg})
	if err != nil {
		t.Fatalf("natsfed.New event_log-only: %v", err)
	}
	defer func() { _ = evEng.Close(context.Background()) }()

	if evEng.Server() == nil || evEng.JetStream() == nil {
		t.Fatalf("expected active in-process JetStream for AG_EVENTS")
	}
	if evEng.LeafAddr() != "" {
		t.Fatalf("expected zero LeafNode port when federation is disabled, got %q", evEng.LeafAddr())
	}
	info, err := os.Stat(evStoreDir)
	if err != nil {
		t.Fatalf("stat storeDir: %v", err)
	}
	if perm := info.Mode().Perm(); perm != 0o700 {
		t.Fatalf("expected storeDir mode 0700, got %04o", perm)
	}

	sink, err := eventlog.NewNATSSink(context.Background(), eventlog.NATSSinkOptions{
		JS:     evEng.JetStream(),
		Stream: cfg.EventLog.Sinks.NATS.Stream,
	})
	if err != nil {
		t.Fatalf("NewNATSSink: %v", err)
	}
	defer func() { _ = sink.Close(context.Background()) }()

	builder := eventlog.NewBuilder(eventlog.BuilderOptions{NodeID: "local"})
	env, err := builder.SessionRegistered(eventlog.SessionRegisteredData{
		SessionID:    "alice",
		Vendor:       "codex",
		Workspace:    "/tmp/ws",
		Mode:         "listen",
		SessionEpoch: 1,
	})
	if err != nil {
		t.Fatalf("build event: %v", err)
	}
	if err := sink.Write(context.Background(), env); err != nil {
		t.Fatalf("sink.Write: %v", err)
	}
	stream, err := evEng.JetStream().Stream(context.Background(), eventlog.DefaultNATSStream)
	if err != nil {
		t.Fatalf("get AG_EVENTS stream: %v", err)
	}
	sInfo, err := stream.Info(context.Background())
	if err != nil || sInfo.State.Msgs != 1 {
		t.Fatalf("expected 1 message in AG_EVENTS, got info=%+v err=%v", sInfo, err)
	}
}

func TestDirectPeerSendReplyWakeAckAndStatus(t *testing.T) {
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{
		"PEER_SECRET": "test-peer-token",
	}

	peersA := map[string]config.FederationPeerConfig{
		"laptop-b": {
			LeafURL:   fmt.Sprintf("nats://127.0.0.1:%d", portB),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			LeafURL:   fmt.Sprintf("nats://127.0.0.1:%d", portA),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}

	botID, _ := core.ParseSessionId("bot-b")
	botSecret, _ := core.ParseSessionSecret("bot-b-secret")
	staticIDsB := map[core.SessionId]broker.ResolvedStaticIdentity{
		botID: {
			Secret:        botSecret,
			AllowTakeover: true,
			Wake: &broker.ResolvedWakeConfig{
				Command:         []string{"/bin/echo", "wake"},
				CooldownSeconds: 30,
				TimeoutSeconds:  60,
			},
		},
	}

	nodeA := startTestNode(t, "laptop-a", config.FederationModePeer, portA, filepath.Join(t.TempDir(), "nats-a"), peersA, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeA.close(t)
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, staticIDsB, nil)
	defer nodeB.close(t)

	aliceID, aliceSec := registerSession(t, nodeA.svc, "alice")

	// Send from alice@laptop-a to dormant bot-b@laptop-b with require_ack=true.
	sendRes, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bot-b@laptop-b"),
		ThreadID:      strPtr("deploy"),
		Body:          "hello across leaf node",
		RequireAck:    boolPtr(true),
	}, nil)
	if err != nil {
		t.Fatalf("Send to bot-b@laptop-b: %v", err)
	}
	origMsgID := sendRes.Data.Message.ID.Int64()

	// Wait for cold-start wake_command on laptop-b AND queued_for_peer -> pending promotion on laptop-a.
	waitUntil(t, 5*time.Second, "bot-b wake_command execution", func() bool {
		return nodeB.wakeExec.count() == 1
	})
	waitUntil(t, 5*time.Second, "laptop-a queued_for_peer -> pending promotion", func() bool {
		m, err := nodeA.svc.GetMessage(&aliceID, &aliceSec, origMsgID, nil)
		return err == nil && m.Message.Status.State() == core.DeliveryStatePending
	})

	// Register bot-b on laptop-b and drain the federated message.
	botSecRaw := botSecret.Expose()
	if _, err := nodeB.svc.Register(context.Background(), broker.RegisterParams{
		SessionID:     strPtr("bot-b"),
		Vendor:        "codex",
		Workspace:     "/tmp/ws-b",
		SessionSecret: &botSecRaw,
	}, nil, nil); err != nil {
		t.Fatalf("Register bot-b: %v", err)
	}

	_, waitRes, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
		SessionID:      strPtr("bot-b"),
		SessionSecret:  &botSecRaw,
		TimeoutSeconds: int64Ptr(0),
	})
	if err != nil {
		t.Fatalf("WaitHTTP bot-b: %v", err)
	}
	if len(waitRes.Data.Messages) != 1 {
		t.Fatalf("expected 1 federated message for bot-b, got %d", len(waitRes.Data.Messages))
	}
	gotMsg := waitRes.Data.Messages[0]
	if gotMsg.FromSession.String() != "alice@laptop-a" || gotMsg.Body == nil || *gotMsg.Body != "hello across leaf node" {
		t.Fatalf("unexpected federated message: %+v", gotMsg)
	}

	// Reverse delivery_receipt should mark alice's outbound mirror row as delivered on laptop-a.
	waitUntil(t, 5*time.Second, "reverse delivery_receipt on laptop-a", func() bool {
		m, err := nodeA.svc.GetMessage(&aliceID, &aliceSec, origMsgID, nil)
		return err == nil && m.Message.Status.State() == core.DeliveryStateDelivered
	})

	// bot-b acknowledges started -> finished; wait for each transition to land on laptop-a
	// so reverse ack ordering is deterministic even across JetStream fetch boundaries.
	if _, err := nodeB.svc.Ack(context.Background(), broker.AckMessageParams{
		SessionID:     strPtr("bot-b"),
		SessionSecret: &botSecRaw,
		MessageID:     gotMsg.ID.Int64(),
		Status:        core.AckStatusStarted,
	}, nil); err != nil {
		t.Fatalf("Ack started: %v", err)
	}
	waitUntil(t, 10*time.Second, "reverse ack started on laptop-a", func() bool {
		m, err := nodeA.svc.GetMessage(&aliceID, &aliceSec, origMsgID, nil)
		return err == nil &&
			m.Message.AckState == core.AckStateStarted &&
			nodeA.sink.countType(eventlog.TypeAckUpdated) == 1
	})

	if _, err := nodeB.svc.Ack(context.Background(), broker.AckMessageParams{
		SessionID:     strPtr("bot-b"),
		SessionSecret: &botSecRaw,
		MessageID:     gotMsg.ID.Int64(),
		Status:        core.AckStatusFinished,
		Note:          strPtr("deployed ok"),
	}, nil); err != nil {
		t.Fatalf("Ack finished: %v", err)
	}

	waitUntil(t, 10*time.Second, "reverse ack finished on laptop-a", func() bool {
		m, err := nodeA.svc.GetMessage(&aliceID, &aliceSec, origMsgID, nil)
		return err == nil &&
			m.Message.AckState == core.AckStateFinished &&
			m.Message.AckNote != nil && *m.Message.AckNote == "deployed ok" &&
			nodeA.sink.countType(eventlog.TypeAckUpdated) == 2
	})

	// Verify CloudEvents ack.updated.v1 on laptop-a recorded accurate previous_ack_state transitions.
	ackEvents := nodeA.sink.eventsOfType(eventlog.TypeAckUpdated)
	if len(ackEvents) != 2 {
		t.Fatalf("expected 2 ack.updated.v1 events on laptop-a, got %d", len(ackEvents))
	}
	var ack1Data, ack2Data eventlog.AckUpdatedData
	if err := json.Unmarshal(ackEvents[0].Data, &ack1Data); err != nil {
		t.Fatalf("unmarshal ack1 CloudEvent: %v", err)
	}
	if err := json.Unmarshal(ackEvents[1].Data, &ack2Data); err != nil {
		t.Fatalf("unmarshal ack2 CloudEvent: %v", err)
	}
	if ack1Data.PreviousAckState != string(core.AckStateUnacked) || ack1Data.AckState != string(core.AckStateStarted) {
		t.Fatalf("unexpected first ack.updated.v1 transition: %+v", ack1Data)
	}
	if ack2Data.PreviousAckState != string(core.AckStateStarted) || ack2Data.AckState != string(core.AckStateFinished) {
		t.Fatalf("unexpected second ack.updated.v1 transition: %+v", ack2Data)
	}

	// Reply from bot-b@laptop-b back to alice@laptop-a.
	if _, err := nodeB.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   strPtr("bot-b"),
		SessionSecret: &botSecRaw,
		ToSession:     strPtr("alice@laptop-a"),
		ThreadID:      strPtr("deploy"),
		Body:          "ack reply from laptop-b",
	}, nil); err != nil {
		t.Fatalf("reply Send: %v", err)
	}

	waitUntil(t, 5*time.Second, "alice receives reply from bot-b@laptop-b", func() bool {
		_, wr, err := nodeA.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
			SessionID:      &aliceID,
			SessionSecret:  &aliceSec,
			TimeoutSeconds: int64Ptr(0),
		})
		return err == nil && len(wr.Data.Messages) == 1 &&
			wr.Data.Messages[0].FromSession.String() == "bot-b@laptop-b" &&
			wr.Data.Messages[0].Body != nil && *wr.Data.Messages[0].Body == "ack reply from laptop-b"
	})

	// Verify CloudEvents emitted on both nodes.
	if nodeA.sink.countType(eventlog.TypeFederationEnqueued) < 1 {
		t.Fatalf("expected federation.enqueued.v1 on laptop-a")
	}
	if nodeB.sink.countType(eventlog.TypeFederationIngested) < 1 {
		t.Fatalf("expected federation.ingested.v1 on laptop-b")
	}

	// Verify read-only GET /federation/status via HTTP router.
	router := server.NewRouter(nodeA.svc, nodeA.cfg, server.RouterOptions{})
	defer router.Close()
	req := httptest.NewRequest(http.MethodGet, "http://127.0.0.1:7337/federation/status", nil)
	rec := httptest.NewRecorder()
	router.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("GET /federation/status returned %d: %s", rec.Code, rec.Body.String())
	}
	var statusResp broker.FederationStatus
	if err := json.Unmarshal(rec.Body.Bytes(), &statusResp); err != nil {
		t.Fatalf("unmarshal /federation/status: %v", err)
	}
	if !statusResp.Enabled || statusResp.Mode != config.FederationModePeer || !statusResp.NATS.Running || statusResp.NodeID != "laptop-a" {
		t.Fatalf("unexpected /federation/status: %+v", statusResp)
	}
	if len(statusResp.Peers) != 1 || statusResp.Peers[0].NodeID != "laptop-b" || !statusResp.Peers[0].Connected || statusResp.Peers[0].Enqueued < 1 {
		t.Fatalf("unexpected peer telemetry in /federation/status: %+v", statusResp.Peers)
	}
}
