package muxe2e

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/server"
	"github.com/nhooey/agentelegraph/internal/storage"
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
	// Mock broker serving GET /healthz and POST /query (sessions + messages).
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
	if obs.Store.MessageCounts.Delivered != 1 {
		t.Fatalf("expected 1 delivered message via HTTP POST /query, got %+v", obs.Store.MessageCounts)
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

func TestCountMatchingMessagesAndRoundTripRejectNilBody(t *testing.T) {
	alphaSID, _ := core.ParseSessionId("agentelegraph-e2e-nilbody-peer-alpha")
	betaSID, _ := core.ParseSessionId("agentelegraph-e2e-nilbody-peer-beta")
	t0, _ := core.NewTimestampMs(10_000)
	t1, _ := core.NewTimestampMs(10_025)
	t2, _ := core.NewTimestampMs(10_100)
	t3, _ := core.NewTimestampMs(10_120)
	msg1, _ := core.NewMessageId(1)
	msg2, _ := core.NewMessageId(2)
	pingBody := "PING live-nonce-42"
	pongBody := "PONG live-nonce-42"

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		var q query.Query
		_ = json.NewDecoder(r.Body).Decode(&q)
		var p1, p2 *string
		if q.EffectiveIncludeBody() {
			if r.Header.Get("X-Agentelegraph-Session-Secret") != "sec-alpha" {
				w.WriteHeader(http.StatusUnauthorized)
				_, _ = w.Write([]byte(`{"error":"unauthorized"}`))
				return
			}
			p1 = &pingBody
			p2 = &pongBody
		}
		_ = json.NewEncoder(w).Encode(query.NewCommandEnvelope(query.QueryResponse{
			View: query.QueryViewMessages,
			Messages: []query.MessageQueryRow{
				{
					ID:          msg1,
					FromSession: alphaSID,
					ToSession:   betaSID,
					Body:        p1,
					State:       core.DeliveryStateDelivered,
					CreatedAt:   t0,
					DeliveredAt: &t1,
				},
				{
					ID:          msg2,
					FromSession: betaSID,
					ToSession:   alphaSID,
					Body:        p2,
					State:       core.DeliveryStateDelivered,
					CreatedAt:   t2,
					DeliveredAt: &t3,
				},
			},
		}))
	}))
	defer srv.Close()

	c := client.FromBaseURL(srv.URL, 5*time.Second)
	runDir := t.TempDir()
	ctx := context.Background()

	// Without credentials, QueryMessages falls back to metadata-only (Body == nil);
	// non-empty bodySubstring must NOT match nil bodies.
	count, err := CountMatchingMessages(ctx, c, runDir, alphaSID.String(), betaSID.String(), "delivered", "PING live-nonce-42")
	if err != nil {
		t.Fatalf("CountMatchingMessages (nil body): %v", err)
	}
	if count != 0 {
		t.Fatalf("CountMatchingMessages with nil body = %d, want 0", count)
	}
	metaCount, err := CountMatchingMessages(ctx, c, runDir, alphaSID.String(), betaSID.String(), "delivered", "")
	if err != nil {
		t.Fatalf("CountMatchingMessages (empty substring): %v", err)
	}
	if metaCount != 1 {
		t.Fatalf("CountMatchingMessages with empty substring = %d, want 1", metaCount)
	}
	pDel, rDel, ta := ExtractRoundTripTimings(ctx, c, runDir, alphaSID.String(), betaSID.String(), "PING live-nonce-42", "PONG live-nonce-42")
	if pDel != nil || rDel != nil || ta != nil {
		t.Fatalf("ExtractRoundTripTimings with nil body = (%v, %v, %v), want all nil", pDel, rDel, ta)
	}

	// Seed a live-scenario credential under xdg-state-peer-alpha/agentelegraph and confirm
	// authenticated queries succeed, match the exact nonce, and reject wrong nonces.
	stateRoot := filepath.Join(peerXDGStateDir(runDir, "peer-alpha"), "agentelegraph")
	if _, err := client.SaveCredential(stateRoot, harness.HarnessClaudeCode, "conv-alpha", client.CredentialUpdate{
		SessionID:     alphaSID.String(),
		SessionSecret: "sec-alpha",
		Vendor:        "claude-code",
	}, 20_000); err != nil {
		t.Fatalf("SaveCredential: %v", err)
	}

	count, err = CountMatchingMessages(ctx, c, runDir, alphaSID.String(), betaSID.String(), "delivered", "PING live-nonce-42")
	if err != nil || count != 1 {
		t.Fatalf("authenticated CountMatchingMessages = (%d, %v), want (1, nil)", count, err)
	}
	wrongCount, err := CountMatchingMessages(ctx, c, runDir, alphaSID.String(), betaSID.String(), "delivered", "PING stale-nonce-99")
	if err != nil || wrongCount != 0 {
		t.Fatalf("wrong-nonce CountMatchingMessages = (%d, %v), want (0, nil)", wrongCount, err)
	}
	pDel, rDel, ta = ExtractRoundTripTimings(ctx, c, runDir, alphaSID.String(), betaSID.String(), "PING live-nonce-42", "PONG live-nonce-42")
	if pDel == nil || *pDel != 25 || rDel == nil || *rDel != 20 || ta == nil || *ta != 75 {
		t.Fatalf("authenticated ExtractRoundTripTimings = (%v, %v, %v), want (25, 20, 75)", pDel, rDel, ta)
	}
}

type statusRecorder struct {
	http.ResponseWriter
	status int
}

func (r *statusRecorder) WriteHeader(code int) {
	r.status = code
	r.ResponseWriter.WriteHeader(code)
}

func TestExecuteTeardownAuthenticatesWaiterCancel(t *testing.T) {
	t.Setenv("TMUX_TMPDIR", t.TempDir())

	t.Run("admin_token_cancel_all", func(t *testing.T) {
		runID := "teardown-admin"
		runDir := filepath.Join(t.TempDir(), "agentelegraph-e2e-"+runID)
		if err := os.MkdirAll(runDir, 0o700); err != nil {
			t.Fatal(err)
		}
		if _, err := ensureBrokerAdminToken(runDir); err != nil {
			t.Fatalf("ensureBrokerAdminToken: %v", err)
		}
		rawToken, ok := ReadBrokerAdminToken(runDir)
		if !ok {
			t.Fatal("expected ReadBrokerAdminToken to succeed")
		}
		adminSec, err := core.ParseSessionSecret(rawToken)
		if err != nil {
			t.Fatalf("ParseSessionSecret: %v", err)
		}

		eff, err := config.LoadShippedDefaults()
		if err != nil {
			t.Fatal(err)
		}
		eff.Config.Server.Host = "127.0.0.1"
		eff.Config.Server.Port = 0
		svc := broker.NewBrokerService(storage.NewInMemoryStore(), broker.DefaultBrokerOptions())
		router := server.NewRouter(svc, eff.Config, server.RouterOptions{AdminToken: &adminSec})
		t.Cleanup(func() {
			router.Close()
			_ = svc.Shutdown(context.Background())
		})

		var cancelHits, authErrors atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			rec := &statusRecorder{ResponseWriter: w, status: http.StatusOK}
			router.ServeHTTP(rec, r)
			if r.URL.Path == "/waiters/cancel" {
				cancelHits.Add(1)
				if rec.status == http.StatusForbidden || rec.status == http.StatusUnauthorized {
					authErrors.Add(1)
				}
			}
		}))
		defer srv.Close()

		portStr := srv.URL[strings.LastIndex(srv.URL, ":")+1:]
		if err := os.WriteFile(filepath.Join(runDir, "broker.port"), []byte(portStr+"\n"), 0o600); err != nil {
			t.Fatal(err)
		}

		report, err := ExecuteTeardown(context.Background(), &RunConfig{
			Command:  CmdTeardown,
			Backend:  BackendTmux,
			RunID:    runID,
			RunDir:   runDir,
			KeepTemp: true,
		})
		if err != nil {
			t.Fatalf("ExecuteTeardown: %v", err)
		}
		if !report.WaitersCancelled {
			t.Fatalf("expected WaitersCancelled == true, got %+v", report)
		}
		if cancelHits.Load() != 1 || authErrors.Load() != 0 {
			t.Fatalf("cancelHits=%d authErrors=%d, want (1, 0)", cancelHits.Load(), authErrors.Load())
		}
	})

	t.Run("session_secret_fallback_without_admin_token", func(t *testing.T) {
		runID := "teardown-secret"
		runDir := filepath.Join(t.TempDir(), "agentelegraph-e2e-"+runID)
		if err := os.MkdirAll(filepath.Join(runDir, "config"), 0o700); err != nil {
			t.Fatal(err)
		}

		eff, err := config.LoadShippedDefaults()
		if err != nil {
			t.Fatal(err)
		}
		eff.Config.Server.Host = "127.0.0.1"
		eff.Config.Server.Port = 0
		svc := broker.NewBrokerService(storage.NewInMemoryStore(), broker.DefaultBrokerOptions())
		// AdminToken nil so unauthenticated or all:true cancel would return 403.
		router := server.NewRouter(svc, eff.Config, server.RouterOptions{})
		t.Cleanup(func() {
			router.Close()
			_ = svc.Shutdown(context.Background())
		})

		var cancelHits, authErrors atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			rec := &statusRecorder{ResponseWriter: w, status: http.StatusOK}
			router.ServeHTTP(rec, r)
			if r.URL.Path == "/waiters/cancel" {
				cancelHits.Add(1)
				if rec.status == http.StatusForbidden || rec.status == http.StatusUnauthorized {
					authErrors.Add(1)
				}
			}
		}))
		defer srv.Close()

		bc := client.FromBaseURL(srv.URL, 5*time.Second)
		sid := "agentelegraph-e2e-" + runID + "-peer-alpha"
		regResp, regErr := bc.RegisterSession(context.Background(), broker.RegisterParams{
			SessionID: &sid,
			Vendor:    "mock",
			Workspace: runDir,
		})
		if regErr != nil || !regResp.IsSuccess() {
			t.Fatalf("RegisterSession: err=%v status=%d", regErr, regResp.StatusCode)
		}

		saved, _ := json.Marshal(mockPeerStateFile{
			SessionID:     sid,
			SessionSecret: regResp.Data.Data.SessionSecret,
		})
		if err := os.WriteFile(peerMockStateFile(runDir, "peer-alpha"), saved, 0o600); err != nil {
			t.Fatal(err)
		}
		portStr := srv.URL[strings.LastIndex(srv.URL, ":")+1:]
		if err := os.WriteFile(filepath.Join(runDir, "broker.port"), []byte(portStr+"\n"), 0o600); err != nil {
			t.Fatal(err)
		}

		report, err := ExecuteTeardown(context.Background(), &RunConfig{
			Command:  CmdTeardown,
			Backend:  BackendTmux,
			RunID:    runID,
			RunDir:   runDir,
			KeepTemp: true,
		})
		if err != nil {
			t.Fatalf("ExecuteTeardown: %v", err)
		}
		if !report.WaitersCancelled {
			t.Fatalf("expected WaitersCancelled == true via session_secret fallback, got %+v", report)
		}
		if cancelHits.Load() != 1 || authErrors.Load() != 0 {
			t.Fatalf("cancelHits=%d authErrors=%d, want (1, 0)", cancelHits.Load(), authErrors.Load())
		}
	})
}

func TestLiveTransportStdioProxyOpenCodeAndCodex(t *testing.T) {
	stubBinDir := t.TempDir()
	for _, bin := range []string{"opencode", "codex"} {
		if err := os.WriteFile(filepath.Join(stubBinDir, bin), nil, 0o755); err != nil {
			t.Fatalf("create stub %s: %v", bin, err)
		}
	}
	t.Setenv("PATH", stubBinDir+string(os.PathListSeparator)+os.Getenv("PATH"))

	const brokerBin = "/usr/local/bin/agentelegraph"
	const port = uint16(17337)
	mcpURL := "http://127.0.0.1:17337/mcp"

	for _, transport := range []TransportArg{TransportStdioProxy, TransportDirectHTTP} {
		t.Run(string(transport), func(t *testing.T) {
			runDir := filepath.Join(t.TempDir(), "agentelegraph-e2e-transport")
			cfg := &RunConfig{
				Command:        CmdApply,
				Backend:        BackendTmux,
				Scenario:       ScenarioLive,
				Transport:      transport,
				Workflows:      CoreOnlyWorkflows(),
				RunID:          "transport",
				TimeoutSeconds: 30,
				Peers: []PeerInput{
					{Role: "peer-alpha", Harness: PeerHarness("opencode"), Vendor: "opencode"},
					{Role: "peer-beta", Harness: PeerHarness("codex"), Vendor: "codex"},
				},
				RunDir: runDir,
			}
			desired := ComputeDesiredSpec(cfg, brokerBin)
			if err := os.MkdirAll(runDir, 0o700); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(filepath.Join(runDir, "broker.port"), []byte(strconv.Itoa(int(port))+"\n"), 0o600); err != nil {
				t.Fatal(err)
			}
			for _, peer := range desired.Peers {
				// Pre-create .git so opEnsureConfigPeer does not shell out to `git init`.
				if err := os.MkdirAll(filepath.Join(peer.WorkDir, ".git"), 0o755); err != nil {
					t.Fatal(err)
				}
				if err := opEnsureConfigPeer(cfg, peer, brokerBin); err != nil {
					t.Fatalf("opEnsureConfigPeer(%s): %v", peer.Role, err)
				}
			}

			// Verify OpenCode staged JSON + OPENCODE_CONFIG_CONTENT env var.
			ocPeer := desired.Peers[0]
			ocCmd, err := BuildPeerCommand(cfg, ocPeer, brokerBin, port, false)
			if err != nil {
				t.Fatalf("BuildPeerCommand(opencode): %v", err)
			}
			var ocEnvJSON string
			for _, arg := range ocCmd {
				if val, ok := strings.CutPrefix(arg, "OPENCODE_CONFIG_CONTENT="); ok {
					ocEnvJSON = val
					break
				}
			}
			if ocEnvJSON == "" {
				t.Fatalf("missing OPENCODE_CONFIG_CONTENT in %v", ocCmd)
			}
			var ocParsed map[string]any
			if err := json.Unmarshal([]byte(ocEnvJSON), &ocParsed); err != nil {
				t.Fatalf("unmarshal OPENCODE_CONFIG_CONTENT: %v", err)
			}
			entry := ocParsed["mcp"].(map[string]any)["agentelegraph"].(map[string]any)
			if transport == TransportStdioProxy {
				if entry["type"] != "local" {
					t.Fatalf("opencode stdio-proxy type = %v, want local (%+v)", entry["type"], entry)
				}
				cmdSlice := entry["command"].([]any)
				wantCmd := []string{brokerBin, "mcp-proxy", "--port", "17337"}
				gotCmd := make([]string, len(cmdSlice))
				for i, v := range cmdSlice {
					gotCmd[i] = v.(string)
				}
				if !slices.Equal(gotCmd, wantCmd) {
					t.Fatalf("opencode stdio-proxy command = %v, want %v", gotCmd, wantCmd)
				}
			} else if entry["type"] != "remote" || entry["url"] != mcpURL {
				t.Fatalf("opencode direct-http entry = %+v, want remote %s", entry, mcpURL)
			}

			// Verify Codex argv `-c` overrides.
			codexPeer := desired.Peers[1]
			codexCmd, err := BuildPeerCommand(cfg, codexPeer, brokerBin, port, false)
			if err != nil {
				t.Fatalf("BuildPeerCommand(codex): %v", err)
			}
			joined := strings.Join(codexCmd, " ")
			if transport == TransportStdioProxy {
				wantCmdFlag := `mcp_servers.agentelegraph.command="` + brokerBin + `"`
				wantArgsFlag := `mcp_servers.agentelegraph.args=["mcp-proxy","--port","17337"]`
				if !slices.Contains(codexCmd, wantCmdFlag) || !slices.Contains(codexCmd, wantArgsFlag) {
					t.Fatalf("codex stdio-proxy argv missing expected -c overrides:\ngot:  %v\nwant: %s and %s", codexCmd, wantCmdFlag, wantArgsFlag)
				}
				if strings.Contains(joined, "mcp_servers.agentelegraph.url=") {
					t.Fatalf("codex stdio-proxy argv must not set .url: %v", codexCmd)
				}
			} else {
				wantURLFlag := `mcp_servers.agentelegraph.url="` + mcpURL + `"`
				if !slices.Contains(codexCmd, wantURLFlag) {
					t.Fatalf("codex direct-http argv missing %s: %v", wantURLFlag, codexCmd)
				}
				if strings.Contains(joined, "mcp_servers.agentelegraph.command=") {
					t.Fatalf("codex direct-http argv must not set .command: %v", codexCmd)
				}
			}
		})
	}
}
