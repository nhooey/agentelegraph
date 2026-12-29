package muxe2e

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

func TestParsersValidation(t *testing.T) {
	if err := ValidateRunID("check-tmux_1.0"); err != nil {
		t.Fatalf("valid run id rejected: %v", err)
	}
	if err := ValidateRunID("-bad"); err == nil {
		t.Fatal("expected invalid leading dash run-id to fail")
	}

	if v, err := ParsePositiveTimeout("45"); err != nil || v != 45 {
		t.Fatalf("ParsePositiveTimeout(45) = (%d, %v)", v, err)
	}
	if _, err := ParsePositiveTimeout("0"); err == nil {
		t.Fatal("expected 0 timeout to fail")
	}

	peers, err := ParsePeersSpec("alpha,beta", ScenarioMock)
	if err != nil || len(peers) != 2 || peers[0].Role != "peer-alpha" || peers[1].Role != "peer-beta" {
		t.Fatalf("ParsePeersSpec mock = (%+v, %v)", peers, err)
	}
	livePeers, err := ParsePeersSpec("agy,claude", ScenarioLive)
	if err != nil || len(livePeers) != 2 || livePeers[0].Harness != "agy" || livePeers[1].Harness != "claude" {
		t.Fatalf("ParsePeersSpec live = (%+v, %v)", livePeers, err)
	}
	if _, err := ParsePeersSpec("only-one", ScenarioMock); err == nil {
		t.Fatal("expected single peer to fail")
	}

	cps, err := ParseCheckpoints("50ms,100ms,2s")
	if err != nil || len(cps) != 3 || cps[0].Duration() != 50*time.Millisecond || cps[2].Duration() != 2*time.Second {
		t.Fatalf("ParseCheckpoints = (%+v, %v)", cps, err)
	}
	if _, err := ParseCheckpoints("10s,5s"); err == nil {
		t.Fatal("expected non-increasing checkpoints to fail")
	}

	wf, err := ParseWorkflows("all")
	if err != nil || len(wf.Kinds()) != 4 || !wf.Has(WorkflowSyncReply) || !wf.Has(WorkflowRestart) {
		t.Fatalf("ParseWorkflows(all) = (%+v, %v)", wf.Kinds(), err)
	}
}

func TestParseTmuxWindowsAndPanes(t *testing.T) {
	windows := ParseTmuxWindows("@0|@@|broker|@@|1\n@1|@@|peer-alpha|@@|1\n")
	if len(windows) != 2 || windows[0].ID != "@0" || windows[1].Name != "peer-alpha" {
		t.Fatalf("unexpected windows: %+v", windows)
	}
	panes := ParseTmuxPanes(
		"%0|@@|broker|@@|1234|@@|0|@@||@@|agentelegraph-e2e-demo:broker\n"+
			"%1|@@|peer-alpha|@@|5678|@@|1|@@|137|@@|agentelegraph-e2e-demo:peer-alpha\n",
		"agentelegraph-e2e-demo:",
	)
	if len(panes) != 2 || !panes[0].Alive || panes[1].Alive || panes[1].DeadStatus == nil || *panes[1].DeadStatus != 137 {
		t.Fatalf("unexpected panes: %+v", panes)
	}
}

func TestLiveVerifyAckToolsAndSentinels(t *testing.T) {
	wrappedClaude := "⏺ ACK_TOOLS=mcp__agentelegraph__query,mcp__agentelegraph__register," +
		"mcp__agentelegraph__revoke,mcp__agentelegraph__send,mcp__agentelegraph__ack,mcp__agentelegrap\n" +
		"  h__wait\n"
	if res := CheckAckToolsScreen(wrappedClaude); !res.OK {
		t.Fatalf("expected wrapped claude ACK_TOOLS to pass, got %+v", res)
	}

	incomplete := "  ACK_TOOLS=register, query, send, ack\n  I am missing revoke and wait here.\n"
	if res := CheckAckToolsScreen(incomplete); res.OK || len(res.Missing) != 2 {
		t.Fatalf("expected 2 missing tools, got %+v", res)
	}

	if err := CheckSentinelOnScreen("  ROUND_TRIP_DONE=e2e-nonce-\n  test-99\n", "ROUND_TRIP_DONE=e2e-nonce-test-99"); err != nil {
		t.Fatalf("expected wrapped sentinel to match: %v", err)
	}

	if !MatchesInkOption("❯ 1. Yes, I trust this folder", "Yes") {
		t.Fatal("expected MatchesInkOption to match")
	}
	if !MatchesAgyThoughtPrompt("Auto mode: on\nThought for 3s") {
		t.Fatal("expected MatchesAgyThoughtPrompt to match")
	}

	// StepAckWait grace window transitions.
	t0 := time.Now()
	step1 := StepAckWait(AckWaitPhase{}, AckScreenState{Kind: AckScreenIncomplete, Error: "missing wait"}, t0, t0.Add(30*time.Second), 8*time.Second)
	if step1.Kind != AckWaitContinue || !step1.NextPhase.InGrace {
		t.Fatalf("expected grace period continue, got %+v", step1)
	}
	step2 := StepAckWait(step1.NextPhase, AckScreenState{Kind: AckScreenIncomplete, Error: "missing wait"}, t0.Add(9*time.Second), t0.Add(30*time.Second), 8*time.Second)
	if step2.Kind != AckWaitFailed {
		t.Fatalf("expected failure after grace window, got %+v", step2)
	}
}

func TestObserveStateViaHTTPPostQuery(t *testing.T) {
	// Mock broker serving GET /healthz and POST /query (sessions + messages) — zero SQLite!
	alphaSID, _ := core.ParseSessionId("agentelegraph-e2e-mock-http-peer-alpha")
	betaSID, _ := core.ParseSessionId("agentelegraph-e2e-mock-http-peer-beta")
	vendor, _ := core.ParseClientVendor("mock")
	nowTs, _ := core.NewTimestampMs(time.Now().UnixMilli())
	msgID, _ := core.NewMessageId(1)
	body := "PING mock-nonce"

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.Path {
		case "/healthz":
			_ = json.NewEncoder(w).Encode(map[string]any{"status": "ok"})
		case "/query":
			var q query.Query
			_ = json.NewDecoder(r.Body).Decode(&q)
			if q.EffectiveView() == query.QueryViewMessages {
				_ = json.NewEncoder(w).Encode(query.NewCommandEnvelope(query.QueryResponse{
					View: query.QueryViewMessages,
					Messages: []query.MessageQueryRow{
						{
							ID:          msgID,
							FromSession: alphaSID,
							ToSession:   betaSID,
							Body:        &body,
							State:       core.DeliveryStateDelivered,
							CreatedAt:   nowTs,
							DeliveredAt: &nowTs,
						},
					},
				}))
				return
			}
			_ = json.NewEncoder(w).Encode(query.NewCommandEnvelope(query.QueryResponse{
				View: query.QueryViewSessions,
				Sessions: []query.SessionQueryRow{
					{
						SessionID:    alphaSID,
						Vendor:       vendor,
						Workspace:    "/tmp/alpha",
						Mode:         core.RegisterModeListen,
						Status:       core.RecipientStatusListening,
						RegisteredAt: nowTs,
						LastSeenAt:   nowTs,
					},
				},
			}))
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()

	portStr := srv.URL[strings.LastIndex(srv.URL, ":")+1:]
	port, err := strconv.Atoi(portStr)
	if err != nil {
		t.Fatalf("parse port: %v", err)
	}

	runDir := filepath.Join(t.TempDir(), "agentelegraph-e2e-mock-http")
	if err := os.MkdirAll(runDir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(runDir, "broker.port"), []byte(strconv.Itoa(port)+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}

	cfg := &RunConfig{
		Command:        CmdObserve,
		Backend:        BackendTmux,
		Scenario:       ScenarioMock,
		Transport:      TransportStdioProxy,
		Workflows:      CoreOnlyWorkflows(),
		RunID:          "mock-http",
		TimeoutSeconds: 45,
		Peers: []PeerInput{
			{Role: "peer-alpha", Harness: PeerHarnessMock, Vendor: "mock"},
			{Role: "peer-beta", Harness: PeerHarnessMock, Vendor: "mock"},
		},
		RunDir: runDir,
	}
	desired := ComputeDesiredSpec(cfg, "agentelegraph")
	obs := ObserveState(context.Background(), cfg, desired)

	if !obs.Broker.HealthzOK {
		t.Fatal("expected HealthzOK == true")
	}
	if len(obs.Broker.Sessions) != 1 || !obs.Peers[0].RegisteredInHTTP || !obs.Peers[0].ListeningInHTTP {
		t.Fatalf("expected peer-alpha registered & listening via HTTP POST /query, got %+v", obs.Peers[0])
	}
	if obs.Peers[1].RegisteredInHTTP {
		t.Fatal("expected peer-beta not registered")
	}
	if obs.SQLite.MessageCounts.Delivered != 1 {
		t.Fatalf("expected 1 delivered message via HTTP POST /query, got %+v", obs.SQLite.MessageCounts)
	}
}

func TestParsePeerCommandAndToolValidation(t *testing.T) {
	if c := ParsePeerCommand("send peer-beta hello world"); c.Kind != PeerCmdSend || c.Target != "peer-beta" || c.Body != "hello world" {
		t.Fatalf("unexpected send parse: %+v", c)
	}
	if c := ParsePeerCommand("send-sync peer-beta 15 PING 123"); c.Kind != PeerCmdSendSync || c.WaitReplySeconds != 15 || c.Body != "PING 123" {
		t.Fatalf("unexpected send-sync parse: %+v", c)
	}
	if c := ParsePeerCommand("revoke last"); c.Kind != PeerCmdRevoke || c.RevokeArg != "last" {
		t.Fatalf("unexpected revoke parse: %+v", c)
	}

	tools := make([]MCPToolDefinition, len(ExpectedMCPTools))
	for i, name := range ExpectedMCPTools {
		tools[i] = MCPToolDefinition{Name: name, Description: "tool " + name}
		tools[i].InputSchema.Type = "object"
	}
	if v := ValidateToolDefinitions(tools); !v.OK {
		t.Fatalf("expected valid tools, got %+v", v)
	}
}
