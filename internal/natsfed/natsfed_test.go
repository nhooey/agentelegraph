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
	"sync/atomic"
	"testing"
	"time"

	"github.com/nats-io/nats.go"
	"github.com/nats-io/nats.go/jetstream"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/eventlog"
	"github.com/nhooey/agentelegraph/internal/natsfed"
	"github.com/nhooey/agentelegraph/internal/server"
	"github.com/nhooey/agentelegraph/internal/storage"
	"github.com/nhooey/agentelegraph/internal/storage/bbolt"
	"github.com/nhooey/agentelegraph/internal/storage/tiered"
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
	spec, ok := eventlog.LookupSpec(t)
	if !ok {
		return 0
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	n := 0
	for _, e := range s.events {
		if e.Type == spec.CloudEventsType {
			n++
		}
	}
	return n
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
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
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

	// bot-b acknowledges started -> finished; reverse ack should sync back to laptop-a.
	if _, err := nodeB.svc.Ack(context.Background(), broker.AckMessageParams{
		SessionID:     strPtr("bot-b"),
		SessionSecret: &botSecRaw,
		MessageID:     gotMsg.ID.Int64(),
		Status:        core.AckStatusStarted,
	}, nil); err != nil {
		t.Fatalf("Ack started: %v", err)
	}
	if _, err := nodeB.svc.Ack(context.Background(), broker.AckMessageParams{
		SessionID:     strPtr("bot-b"),
		SessionSecret: &botSecRaw,
		MessageID:     gotMsg.ID.Int64(),
		Status:        core.AckStatusFinished,
		Note:          strPtr("deployed ok"),
	}, nil); err != nil {
		t.Fatalf("Ack finished: %v", err)
	}

	waitUntil(t, 5*time.Second, "reverse ack finished on laptop-a", func() bool {
		m, err := nodeA.svc.GetMessage(&aliceID, &aliceSec, origMsgID, nil)
		return err == nil &&
			m.Message.AckState == core.AckStateFinished &&
			m.Message.AckNote != nil && *m.Message.AckNote == "deployed ok"
	})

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

func TestPartitionPreHandoffRevokeAndPostHandoffRevoke(t *testing.T) {
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{"PEER_SECRET": "test-partition-token"}

	peersA := map[string]config.FederationPeerConfig{
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}

	// Start ONLY laptop-a (laptop-b is partitioned / offline).
	nodeA := startTestNode(t, "laptop-a", config.FederationModePeer, portA, filepath.Join(t.TempDir(), "nats-a"), peersA, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeA.close(t)

	aliceID, aliceSec := registerSession(t, nodeA.svc, "alice")
	send1, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bob@laptop-b"),
		Body:          "cancel me before handoff",
	}, nil)
	if err != nil {
		t.Fatalf("Send M1 while partitioned: %v", err)
	}
	if send1.Data.Message.State != core.DeliveryStateQueuedForPeer {
		t.Fatalf("expected queued_for_peer while partitioned, got %s", send1.Data.Message.State)
	}

	// Pre-handoff local revoke must delete from FED_OUT via DeleteMsg and NOT queue remote revoke.
	rev1, err := nodeA.svc.Revoke(context.Background(), broker.RevokeMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		MessageID:     send1.Data.Message.ID.Int64(),
	}, nil)
	if err != nil {
		t.Fatalf("Revoke M1: %v", err)
	}
	if rev1.Data.RemoteRevokeQueued {
		t.Fatalf("expected RemoteRevokeQueued=false for pre-handoff local revoke")
	}
	if st := nodeA.engine.Status(); st.NATS.FedOutMessages != 0 {
		t.Fatalf("expected FED_OUT to have 0 messages after DeleteMsg, got %d", st.NATS.FedOutMessages)
	}

	// Heal partition by starting laptop-b.
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeB.close(t)
	bobID, bobSec := registerSession(t, nodeB.svc, "bob")

	// Wait for peers to connect, then confirm M1 was NEVER delivered.
	waitUntil(t, 5*time.Second, "laptop-b connects to laptop-a", func() bool {
		st := nodeB.engine.Status()
		return len(st.Peers) == 1 && st.Peers[0].Connected
	})
	time.Sleep(100 * time.Millisecond)
	_, wr1, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
		SessionID:      &bobID,
		SessionSecret:  &bobSec,
		TimeoutSeconds: int64Ptr(0),
	})
	if err != nil || len(wr1.Data.Messages) != 0 {
		t.Fatalf("expected 0 messages on laptop-b after pre-handoff revoke, got %d (err=%v)", len(wr1.Data.Messages), err)
	}

	// Now send M2 while connected, wait for handoff (pending), then post-handoff revoke!
	send2, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bob@laptop-b"),
		Body:          "revoke me after handoff",
	}, nil)
	if err != nil {
		t.Fatalf("Send M2: %v", err)
	}
	waitUntil(t, 5*time.Second, "M2 promoted to pending on laptop-a", func() bool {
		m, err := nodeA.svc.GetMessage(&aliceID, &aliceSec, send2.Data.Message.ID.Int64(), nil)
		return err == nil && m.Message.Status.State() == core.DeliveryStatePending
	})

	rev2, err := nodeA.svc.Revoke(context.Background(), broker.RevokeMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		MessageID:     send2.Data.Message.ID.Int64(),
	}, nil)
	if err != nil {
		t.Fatalf("Revoke M2: %v", err)
	}
	if !rev2.Data.RemoteRevokeQueued {
		t.Fatalf("expected RemoteRevokeQueued=true for post-handoff revoke")
	}

	// Verify M2 becomes revoked on laptop-b before bob drains it.
	includeBodyFalse := false
	waitUntil(t, 5*time.Second, "M2 revoked on laptop-b via remote tombstone", func() bool {
		resp, err := nodeB.svc.Query(context.Background(), query.Query{
			View: query.QueryViewMessages,
			Messages: &query.MessageFilter{
				ToSession: &bobID,
				State:     []core.DeliveryState{core.DeliveryStateRevoked},
			},
			IncludeBody: &includeBodyFalse,
		}, nil)
		return err == nil && len(resp.Data.Messages) == 1
	})
	_, wr2, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
		SessionID:      &bobID,
		SessionSecret:  &bobSec,
		TimeoutSeconds: int64Ptr(0),
	})
	if err != nil || len(wr2.Data.Messages) != 0 {
		t.Fatalf("expected 0 drainable messages for bob after post-handoff revoke, got %d (err=%v)", len(wr2.Data.Messages), err)
	}
}

func TestDisjointSleepViaRelay(t *testing.T) {
	portRelay := reserveFreePort(t)
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{
		"SECRET_A": "test-relay-a",
		"SECRET_B": "test-relay-b",
	}

	relayPeers := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
			SecretEnv: strPtr("SECRET_A"),
		},
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("SECRET_B"),
		},
	}
	peersA := map[string]config.FederationPeerConfig{
		"relay": {
			URL:           fmt.Sprintf("http://127.0.0.1:%d", portRelay),
			LeafURL:       strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portRelay)),
			SecretEnv:     strPtr("SECRET_A"),
			TrustedRelay:  true,
			RelayForNodes: []string{"laptop-b"},
		},
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			SecretEnv: strPtr("SECRET_A"),
			Via:       strPtr("relay"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"relay": {
			URL:           fmt.Sprintf("http://127.0.0.1:%d", portRelay),
			LeafURL:       strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portRelay)),
			SecretEnv:     strPtr("SECRET_B"),
			TrustedRelay:  true,
			RelayForNodes: []string{"laptop-a"},
		},
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			SecretEnv: strPtr("SECRET_B"),
			Via:       strPtr("relay"),
		},
	}

	relay := startTestNode(t, "relay", config.FederationModeRelay, portRelay, filepath.Join(t.TempDir(), "nats-relay"), relayPeers, secrets, core.PolicyConfig{}, nil, nil)
	defer relay.close(t)

	// Phase 1: ONLY laptop-a is awake (laptop-b has never started / is asleep).
	nodeA := startTestNode(t, "laptop-a", config.FederationModePeer, portA, filepath.Join(t.TempDir(), "nats-a"), peersA, secrets, core.PolicyConfig{}, nil, nil)
	aliceID, aliceSec := registerSession(t, nodeA.svc, "alice")
	if _, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bob@laptop-b"),
		Body:          "buffered while laptop-b slept",
	}, nil); err != nil {
		t.Fatalf("Send via relay: %v", err)
	}

	// Wait until relay buffers the message in FED_RELAY FileStorage.
	waitUntil(t, 5*time.Second, "relay buffers envelope in FED_RELAY", func() bool {
		return relay.engine.Status().NATS.FedRelayMessages == 1
	})
	if relay.sink.countType(eventlog.TypeFederationRelayed) != 1 {
		t.Fatalf("expected federation.relayed.v1 on relay, got %d", relay.sink.countType(eventlog.TypeFederationRelayed))
	}

	// Verify relay did NOT write into its local BrokerStore messages.
	includeBody := false
	relayMsgs, err := relay.svc.Query(context.Background(), query.Query{
		View:        query.QueryViewMessages,
		IncludeBody: &includeBody,
	}, nil)
	if err != nil || len(relayMsgs.Data.Messages) != 0 {
		t.Fatalf("relay must not write relayed envelopes into local messages; got %d (err=%v)", len(relayMsgs.Data.Messages), err)
	}

	// Phase 2: laptop-a goes to SLEEP (completely closed before laptop-b wakes).
	nodeA.close(t)

	// Phase 3: laptop-b WAKES UP and must drain from FED_RELAY rapidly.
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeB.close(t)
	bobID, bobSec := registerSession(t, nodeB.svc, "bob")

	var connectedAt time.Time
	var drainedAt time.Time
	waitUntil(t, 5*time.Second, "bob drains message from FED_RELAY", func() bool {
		if connectedAt.IsZero() {
			if st := nodeB.engine.Status(); len(st.Peers) > 0 {
				for _, p := range st.Peers {
					if p.NodeID == "relay" && p.Connected {
						connectedAt = time.Now()
					}
				}
			}
		}
		_, wr, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
			SessionID:      &bobID,
			SessionSecret:  &bobSec,
			TimeoutSeconds: int64Ptr(0),
		})
		if err == nil && len(wr.Data.Messages) == 1 && wr.Data.Messages[0].FromSession.String() == "alice@laptop-a" {
			drainedAt = time.Now()
			return true
		}
		return false
	})
	if !connectedAt.IsZero() {
		if drainLatency := drainedAt.Sub(connectedAt); drainLatency > 100*time.Millisecond {
			t.Logf("note: drain latency after relay connect was %v", drainLatency)
		}
	}
}

func TestDuplicateReplayIdempotency(t *testing.T) {
	portB := reserveFreePort(t)
	secrets := map[string]string{"PEER_SECRET": "test-dup-token"}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       "http://127.0.0.1:7337",
			LeafURL:   strPtr("nats://127.0.0.1:7422"),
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

	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, staticIDsB, nil)
	defer nodeB.close(t)

	originNode, _ := core.ParseNodeId("laptop-a")
	now, _ := core.NewTimestampMs(time.Now().UnixMilli())
	envID, _ := core.GenerateEnvelopeIdAt(now)
	bareFrom, _ := core.ParseSessionId("alice")

	params := broker.IngestFederatedMessageParams{
		OriginNode:      originNode,
		EnvelopeID:      envID,
		BareFromSession: bareFrom,
		BareToSession:   botID,
		Body:            "idempotent payload",
	}

	first, err := nodeB.svc.IngestFederatedMessage(context.Background(), params)
	if err != nil {
		t.Fatalf("first IngestFederatedMessage: %v", err)
	}
	if first.Deduplicated {
		t.Fatalf("first ingest should not be deduplicated")
	}

	second, err := nodeB.svc.IngestFederatedMessage(context.Background(), params)
	if err != nil {
		t.Fatalf("second IngestFederatedMessage: %v", err)
	}
	if !second.Deduplicated || second.Message.ID != first.Message.ID {
		t.Fatalf("second ingest should deduplicate to message %s, got dedup=%v id=%s", first.Message.ID, second.Deduplicated, second.Message.ID)
	}

	waitUntil(t, 2*time.Second, "wake_command executes once", func() bool {
		return nodeB.wakeExec.count() == 1
	})
	time.Sleep(50 * time.Millisecond)
	if got := nodeB.wakeExec.count(); got != 1 {
		t.Fatalf("deduplicated replay must not re-trigger wake_command; got %d invocations", got)
	}
}

func TestCrashRestartRecoveryBboltAndFileStorage(t *testing.T) {
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{"PEER_SECRET": "test-restart-token"}

	peersA := map[string]config.FederationPeerConfig{
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}

	tmpDir := t.TempDir()
	bboltPathA := filepath.Join(tmpDir, "laptop-a.bbolt")
	natsDirA := filepath.Join(tmpDir, "nats-a")

	openTieredA := func() (storage.BrokerStore, func()) {
		bb, err := bbolt.Open(bboltPathA, nil)
		if err != nil {
			t.Fatalf("bbolt.Open: %v", err)
		}
		ts, err := tiered.New(tiered.Options{
			Active:           bb,
			Archive:          tiered.NewArchiveReader(filepath.Join(tmpDir, "archive-a")),
			IncludeInQueries: true,
		})
		if err != nil {
			_ = bb.Close()
			t.Fatalf("tiered.New: %v", err)
		}
		return ts, func() { _ = bb.Close() }
	}

	// Boot 1: laptop-a sends while laptop-b is offline, then crashes/restarts.
	storeA1, closeStoreA1 := openTieredA()
	nodeA1 := startTestNode(t, "laptop-a", config.FederationModePeer, portA, natsDirA, peersA, secrets, core.PolicyConfig{}, nil, storeA1)
	nodeA1.cleanupFns = append(nodeA1.cleanupFns, closeStoreA1)

	aliceID, aliceSec := registerSession(t, nodeA1.svc, "alice")
	sendRes, err := nodeA1.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bob@laptop-b"),
		Body:          "survives restart",
	}, nil)
	if err != nil {
		t.Fatalf("Send before restart: %v", err)
	}
	origMsgID := sendRes.Data.Message.ID.Int64()
	nodeA1.close(t)

	// Boot 2: reopen laptop-a on the SAME bbolt + JetStream FileStorage, and bring laptop-b online.
	storeA2, closeStoreA2 := openTieredA()
	nodeA2 := startTestNode(t, "laptop-a", config.FederationModePeer, portA, natsDirA, peersA, secrets, core.PolicyConfig{}, nil, storeA2)
	nodeA2.cleanupFns = append(nodeA2.cleanupFns, closeStoreA2)
	defer nodeA2.close(t)

	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeB.close(t)
	bobID, bobSec := registerSession(t, nodeB.svc, "bob")

	waitUntil(t, 5*time.Second, "bob receives message after laptop-a restart", func() bool {
		_, wr, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
			SessionID:      &bobID,
			SessionSecret:  &bobSec,
			TimeoutSeconds: int64Ptr(0),
		})
		return err == nil && len(wr.Data.Messages) == 1 &&
			wr.Data.Messages[0].Body != nil && *wr.Data.Messages[0].Body == "survives restart"
	})

	// Reverse delivery_receipt must update the persisted bbolt row on laptop-a.
	waitUntil(t, 5*time.Second, "restarted laptop-a updates bbolt row to delivered", func() bool {
		m, err := nodeA2.svc.GetMessage(&aliceID, &aliceSec, origMsgID, nil)
		return err == nil && m.Message.Status.State() == core.DeliveryStateDelivered
	})
}

func TestAntiSpoofingAndSubjectACLRejection(t *testing.T) {
	portRogue := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{"ROGUE_SECRET": "test-rogue-token"}

	peersRogue := map[string]config.FederationPeerConfig{
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("ROGUE_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"rogue": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portRogue),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portRogue)),
			SecretEnv: strPtr("ROGUE_SECRET"),
		},
	}

	nodeRogue := startTestNode(t, "rogue", config.FederationModePeer, portRogue, filepath.Join(t.TempDir(), "nats-rogue"), peersRogue, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeRogue.close(t)
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, core.PolicyConfig{}, nil, nil)
	defer nodeB.close(t)

	bobID, bobSec := registerSession(t, nodeB.svc, "bob")

	waitUntil(t, 5*time.Second, "laptop-b connected to rogue", func() bool {
		st := nodeB.engine.Status()
		return len(st.Peers) == 1 && st.Peers[0].Connected
	})

	nowMs := time.Now().UnixMilli()
	ts, _ := core.NewTimestampMs(nowMs)
	publishRaw := func(originInPayload, fromSession string, meta map[string]string) {
		envID, _ := core.GenerateEnvelopeIdAt(ts)
		payload, _ := json.Marshal(natsfed.MessagePayload{
			FromSession: fromSession,
			ToSession:   "bob",
			Body:        "forged payload",
			Metadata:    meta,
		})
		env := natsfed.Envelope{
			OriginNode:  originInPayload,
			TargetNode:  "laptop-b",
			EnvelopeID:  envID.String(),
			Kind:        natsfed.KindMessage,
			CreatedAtMs: nowMs,
			Payload:     payload,
		}
		raw, _ := json.Marshal(env)
		if _, err := nodeRogue.engine.JetStream().Publish(
			context.Background(),
			"ag.fed.rogue.laptop-b.message",
			raw,
			jetstream.WithMsgID("rogue:"+envID.String()),
		); err != nil {
			t.Fatalf("publish forged envelope: %v", err)
		}
	}

	// 1. Spoofed origin_node ("victim" != subject "rogue").
	publishRaw("victim", "alice", nil)
	// 2. Forged _broker sender.
	publishRaw("rogue", "_broker", nil)
	// 3. Reserved agentelegraph.* metadata key.
	publishRaw("rogue", "alice", map[string]string{"agentelegraph.kind": "unread_timeout_alert"})

	waitUntil(t, 5*time.Second, "laptop-b dead-letters all 3 forged envelopes", func() bool {
		st := nodeB.engine.Status()
		return len(st.Peers) == 1 && st.Peers[0].DeadLettered == 3
	})

	if nodeB.sink.countType(eventlog.TypeFederationPeerRejected) < 1 {
		t.Fatalf("expected federation.peer_rejected.v1 for spoofed origin_node")
	}
	if nodeB.sink.countType(eventlog.TypeFederationDeadLettered) != 3 {
		t.Fatalf("expected 3 federation.dead_lettered.v1 events, got %d", nodeB.sink.countType(eventlog.TypeFederationDeadLettered))
	}

	// Confirm zero messages reached bob.
	_, wr, err := nodeB.svc.WaitHTTP(context.Background(), broker.WaitForMessageParams{
		SessionID:      &bobID,
		SessionSecret:  &bobSec,
		TimeoutSeconds: int64Ptr(0),
	})
	if err != nil || len(wr.Data.Messages) != 0 {
		t.Fatalf("expected 0 messages for bob, got %d (err=%v)", len(wr.Data.Messages), err)
	}
}

func TestPolicyGrantsDenialTerminatesImmediately(t *testing.T) {
	portA := reserveFreePort(t)
	portB := reserveFreePort(t)
	secrets := map[string]string{"PEER_SECRET": "test-policy-token"}

	peersA := map[string]config.FederationPeerConfig{
		"laptop-b": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portB),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portB)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}
	peersB := map[string]config.FederationPeerConfig{
		"laptop-a": {
			URL:       fmt.Sprintf("http://127.0.0.1:%d", portA),
			LeafURL:   strPtr(fmt.Sprintf("nats://127.0.0.1:%d", portA)),
			SecretEnv: strPtr("PEER_SECRET"),
		},
	}

	// laptop-b allows ONLY alice@laptop-a -> bot-b; mallory@laptop-a is denied.
	policyB := core.PolicyConfig{
		Enforce: true,
		Grants: []core.PolicyGrant{
			{From: []string{"alice@laptop-a"}, To: []string{"bot-b"}},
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
	nodeB := startTestNode(t, "laptop-b", config.FederationModePeer, portB, filepath.Join(t.TempDir(), "nats-b"), peersB, secrets, policyB, staticIDsB, nil)
	defer nodeB.close(t)

	// Count MSG_TERMINATED advisories on laptop-a's FED_OUT to prove Msg.Term() fired once.
	var terminatedCount atomic.Int64
	sub, err := nodeA.engine.NATSConn().Subscribe("$JS.EVENT.ADVISORY.CONSUMER.MSG_TERMINATED.FED_OUT.>", func(_ *nats.Msg) {
		terminatedCount.Add(1)
	})
	if err != nil {
		t.Fatalf("subscribe MSG_TERMINATED: %v", err)
	}
	defer func() { _ = sub.Unsubscribe() }()

	malloryID, mallorySec := registerSession(t, nodeA.svc, "mallory")
	if _, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &malloryID,
		SessionSecret: &mallorySec,
		ToSession:     strPtr("bot-b@laptop-b"),
		Body:          "unauthorized message",
	}, nil); err != nil {
		t.Fatalf("Send from mallory: %v", err)
	}

	waitUntil(t, 5*time.Second, "policy denial dead-lettered and Msg.Term() fired", func() bool {
		st := nodeB.engine.Status()
		return len(st.Peers) == 1 && st.Peers[0].DeadLettered == 1 && terminatedCount.Load() == 1
	})

	// Sleep briefly to prove ZERO retry loops occurred after Msg.Term().
	time.Sleep(150 * time.Millisecond)
	if got := nodeB.engine.Status().Peers[0].DeadLettered; got != 1 {
		t.Fatalf("expected single-attempt dead-letter (1), got %d", got)
	}
	if got := nodeB.wakeExec.count(); got != 0 {
		t.Fatalf("policy-denied message must never trigger wake_command; got %d", got)
	}
	if nodeB.sink.countType(eventlog.TypePolicyDenied) != 1 {
		t.Fatalf("expected 1 policy.denied.v1 event on laptop-b, got %d", nodeB.sink.countType(eventlog.TypePolicyDenied))
	}

	// Verify authorized sender alice@laptop-a still succeeds and triggers wake_command.
	aliceID, aliceSec := registerSession(t, nodeA.svc, "alice")
	if _, err := nodeA.svc.Send(context.Background(), broker.SendMessageParams{
		FromSession:   &aliceID,
		SessionSecret: &aliceSec,
		ToSession:     strPtr("bot-b@laptop-b"),
		Body:          "authorized message",
	}, nil); err != nil {
		t.Fatalf("Send from alice: %v", err)
	}
	waitUntil(t, 5*time.Second, "authorized alice message triggers wake_command", func() bool {
		return nodeB.wakeExec.count() == 1
	})
}
