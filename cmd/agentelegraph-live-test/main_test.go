package main

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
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

func intPtr(v int) *int       { return &v }
func i64Ptr(v int64) *int64   { return &v }
func u64Ptr(v uint64) *uint64 { return &v }
func boolPtr(v bool) *bool    { return &v }
func sPtr(v string) *string   { return &v }

func sampleRunOutputs() []AgentRunOutput {
	return []AgentRunOutput{
		{
			Harness: harness.HarnessClaudeCode, Role: AgentRoleInitiator,
			SpawnEpochMs: 10000, ExitEpochMs: 28000, WallMs: 18000,
			Success: true, ExitCode: intPtr(0),
			StdoutPath: "claude.stdout.log", StderrPath: "claude.stderr.log",
		},
		{
			Harness: harness.HarnessAntigravity, Role: AgentRoleRelay,
			SpawnEpochMs: 1000, ExitEpochMs: 21500, WallMs: 20500,
			Success: true, ExitCode: intPtr(0),
			StdoutPath: "agy.stdout.log", StderrPath: "agy.stderr.log",
		},
		{
			Harness: harness.HarnessCodex, Role: AgentRoleRelay,
			SpawnEpochMs: 1010, ExitEpochMs: 25010, WallMs: 24000,
			Success: true, ExitCode: intPtr(0),
			StdoutPath: "codex.stdout.log", StderrPath: "codex.stderr.log",
		},
	}
}

func sampleSessions() []StoredSessionRow {
	return []StoredSessionRow{
		{SessionID: "agy-test", Vendor: "antigravity", RegisteredAtMs: 5200, LastSeenAtMs: 20000},
		{SessionID: "claude-test", Vendor: "claude-code", RegisteredAtMs: 13500, LastSeenAtMs: 27500},
		{SessionID: "codex-test", Vendor: "codex", RegisteredAtMs: 7010, LastSeenAtMs: 24500},
	}
}

func sampleMessages() []StoredMessageRow {
	return []StoredMessageRow{
		{
			ID: 1, FromSession: "claude-test", ToSession: "agy-test",
			Body: "RELAY relay-abc12345: claude-test", DeliveryState: "delivered",
			CreatedAtMs: 15000, DeliveredAtMs: i64Ptr(15006),
		},
		{
			ID: 2, FromSession: "agy-test", ToSession: "codex-test",
			Body: "RELAY relay-abc12345: claude-test -> agy-test", DeliveryState: "delivered",
			CreatedAtMs: 19206, DeliveredAtMs: i64Ptr(19211),
		},
		{
			ID: 3, FromSession: "codex-test", ToSession: "claude-test",
			Body: "RELAY relay-abc12345: claude-test -> agy-test -> codex-test", DeliveryState: "delivered",
			CreatedAtMs: 23711, DeliveredAtMs: i64Ptr(23715),
		},
	}
}

func TestBuildBenchmarkReportAndTables(t *testing.T) {
	order := []harness.Harness{harness.HarnessClaudeCode, harness.HarnessAntigravity, harness.HarnessCodex}
	report, err := BuildBenchmarkReport(BenchmarkInputs{
		Nonce:                   "relay-abc12345",
		AgentsOrder:             order,
		BrokerStartupMs:         45,
		PeerRegistrationPhaseMs: 8900,
		TotalWallMs:             28500,
		RunOutputs:              sampleRunOutputs(),
		Sessions:                sampleSessions(),
		Messages:                sampleMessages(),
	})
	if err != nil {
		t.Fatalf("BuildBenchmarkReport: %v", err)
	}
	if report.RingRoundTripMs == nil || *report.RingRoundTripMs != 8715 {
		t.Fatalf("RingRoundTripMs = %v, want 8715", report.RingRoundTripMs)
	}
	if report.Agents[0].RegistrationMs != 3500 || report.Agents[1].RegistrationMs != 4200 || report.Agents[2].RegistrationMs != 6000 {
		t.Fatalf("unexpected agent registrations: %+v", report.Agents)
	}
	if report.Hops[0].BrokerDeliveryMs != 6 || report.Hops[0].HopTurnMs != nil {
		t.Fatalf("unexpected hop 0: %+v", report.Hops[0])
	}
	if report.Hops[1].HopTurnMs == nil || *report.Hops[1].HopTurnMs != 4200 {
		t.Fatalf("unexpected hop 1: %+v", report.Hops[1])
	}

	rendered := FormatBenchmarkTables(report)
	for _, needle := range []string{
		"Benchmark Summary (nonce: relay-abc12345)",
		"Broker startup:              45 ms",
		"Ring round-trip:           8715 ms",
		"┌",
		"claude-test -> agy-test",
		"4200 ms",
		"4500 ms",
	} {
		if !strings.Contains(rendered, needle) {
			t.Fatalf("missing %q in rendered tables:\n%s", needle, rendered)
		}
	}
	if strings.Contains(rendered, "\x1b") {
		t.Fatal("plain benchmark tables must emit zero ANSI")
	}

	// Reject missing hop.
	msgs := sampleMessages()
	_, err = BuildBenchmarkReport(BenchmarkInputs{
		Nonce:       "relay-abc12345",
		AgentsOrder: order,
		RunOutputs:  sampleRunOutputs(),
		Sessions:    sampleSessions(),
		Messages:    msgs[:2],
	})
	if err == nil || !strings.Contains(err.Error(), "codex-test") {
		t.Fatalf("expected missing hop error, got %v", err)
	}
}

func TestContinueResumeTableAndCLIFlags(t *testing.T) {
	if ok, _ := ContinueResumeSupport(harness.HarnessAntigravity); !ok {
		t.Fatal("expected agy to support --continue")
	}
	if ok, _ := ContinueResumeSupport(harness.HarnessClaudeCode); !ok {
		t.Fatal("expected claude to support --continue")
	}
	if ok, _ := ContinueResumeSupport(harness.HarnessGrok); !ok {
		t.Fatal("expected grok to support --continue")
	}
	if ok, _ := ContinueResumeSupport(harness.HarnessOpenCode); !ok {
		t.Fatal("expected opencode to support --continue")
	}
	if ok, reason := ContinueResumeSupport(harness.HarnessCodex); ok || !strings.Contains(reason, "codex") {
		t.Fatalf("expected codex unsupported, got (%v, %q)", ok, reason)
	}

	var captured *liveTestConfig
	var stdout, stderr bytes.Buffer
	cmd := newRootCmd(&stdout, &stderr, func(_ context.Context, cfg *liveTestConfig, _ io.Writer) (BenchmarkReport, error) {
		copied := *cfg
		captured = &copied
		return BenchmarkReport{
			Nonce: "n1",
			ContinueResume: []ContinueResumeBenchmark{
				{
					Agent: "claude", SessionID: "claude-test", Supported: true,
					RelaunchRegisterMs: i64Ptr(1850), WallMs: u64Ptr(4200),
					SessionIDPreserved: boolPtr(true), ExitCode: intPtr(0), Success: true,
				},
				{
					Agent: "codex", SessionID: "codex-test", Supported: false,
					SkippedReason: sPtr("codex CLI does not support --continue resume flag"),
					Success:       true,
				},
			},
		}, nil
	})
	cmd.SetArgs([]string{"--agents", "claude,grok", "--test-continue", "--json"})
	if err := cmd.Execute(); err != nil {
		t.Fatalf("Execute: %v", err)
	}
	if captured == nil || !captured.testContinue || len(captured.agents) != 2 || captured.agents[1] != harness.HarnessGrok {
		t.Fatalf("unexpected captured config: %+v", captured)
	}
	var parsed BenchmarkReport
	if err := json.Unmarshal(stdout.Bytes(), &parsed); err != nil {
		t.Fatalf("unmarshal stdout JSON: %v\n%s", err, stdout.String())
	}
	if len(parsed.ContinueResume) != 2 || parsed.ContinueResume[1].Supported {
		t.Fatalf("unexpected continue_resume JSON: %+v", parsed.ContinueResume)
	}
}

func TestHeadlessAgyMCPConfigAndPrompts(t *testing.T) {
	cfg := BuildHeadlessAgyMCPConfig("http://127.0.0.1:7337/mcp")
	servers := cfg["mcpServers"].(map[string]any)
	broker := servers["broker"].(map[string]any)
	if broker["url"] != "http://127.0.0.1:7337/mcp" || broker["timeoutSeconds"] != -1 {
		t.Fatalf("unexpected broker config: %+v", broker)
	}
	tools := broker["tools"].(map[string]any)
	for _, name := range []string{"register", "query", "send", "revoke", "wait", "ack"} {
		toolCfg := tools[name].(map[string]any)
		if toolCfg["eager"] != true || toolCfg["background"] != nil {
			t.Fatalf("unexpected tool config for %s: %+v", name, toolCfg)
		}
	}

	relay := buildRelayPrompt(harness.HarnessAntigravity, harness.HarnessCodex, "sec-agy", "/tmp/ws", 45)
	if !strings.Contains(relay, `session_secret="sec-agy"`) {
		t.Fatalf("relay prompt missing session_secret: %s", relay)
	}
	initP := buildInitiatorPrompt(
		harness.HarnessClaudeCode,
		harness.HarnessAntigravity,
		[]harness.Harness{harness.HarnessClaudeCode, harness.HarnessAntigravity},
		"sec-claude", "relay-1234", "/tmp/ws", 45,
	)
	if !strings.Contains(initP, `session_secret="sec-claude"`) {
		t.Fatalf("initiator prompt missing session_secret: %s", initP)
	}
	cont := buildContinuePrompt(harness.HarnessClaudeCode, "sec-claude", "/tmp/ws", "relay-1234-cont")
	if !strings.Contains(cont, `session_secret="sec-claude"`) {
		t.Fatalf("continue prompt missing session_secret: %s", cont)
	}
}

type statusCaptureWriter struct {
	http.ResponseWriter
	status int
}

func (w *statusCaptureWriter) WriteHeader(code int) {
	w.status = code
	w.ResponseWriter.WriteHeader(code)
}

func TestReadBrokerTelemetryAuthenticatesBodyQueriesWithout401(t *testing.T) {
	root := t.TempDir()
	dbPath := filepath.Join(root, "broker.bbolt")
	sessionSecrets := map[string]string{
		"claude-test": "live-sec-claude-001",
		"agy-test":    "live-sec-agy-002",
		"codex-test":  "live-sec-codex-003",
	}

	cfgPath, err := writeLiveTestBrokerConfig(root, dbPath, sessionSecrets)
	if err != nil {
		t.Fatalf("writeLiveTestBrokerConfig: %v", err)
	}
	rawCfg, err := os.ReadFile(cfgPath)
	if err != nil {
		t.Fatalf("read broker.yaml: %v", err)
	}
	eff, err := config.LoadConfig(&config.NamedYAML{Label: cfgPath, YAML: string(rawCfg)}, nil, config.FlagOverrides{})
	if err != nil {
		t.Fatalf("config.LoadConfig: %v", err)
	}
	if eff.Config.Storage.BboltPath != dbPath {
		t.Fatalf("Storage.BboltPath = %q, want %q", eff.Config.Storage.BboltPath, dbPath)
	}
	resolvedIDs, err := broker.ResolveStaticIdentities(eff.Config.Sessions.Identities, root)
	if err != nil {
		t.Fatalf("ResolveStaticIdentities: %v", err)
	}

	opts := broker.DefaultBrokerOptions()
	opts.StaticIdentities = resolvedIDs
	svc := broker.NewBrokerService(storage.NewInMemoryStore(), opts)
	eff.Config.Server.Host = "127.0.0.1"
	eff.Config.Server.Port = 0
	router := server.NewRouter(svc, eff.Config, server.RouterOptions{})
	t.Cleanup(func() {
		router.Close()
		_ = svc.Shutdown(context.Background())
	})

	var unauthorizedCount atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		cw := &statusCaptureWriter{ResponseWriter: w, status: http.StatusOK}
		router.ServeHTTP(cw, r)
		if cw.status == http.StatusUnauthorized {
			unauthorizedCount.Add(1)
		}
	}))
	defer srv.Close()

	bc := client.FromBaseURL(srv.URL, 5*time.Second)
	ctx := context.Background()

	// Sanity check: an unauthenticated IncludeBody:true query must fail with HTTP 401.
	incBody := true
	unauthResp, err := bc.Query(ctx, query.Query{View: query.QueryViewMessages, IncludeBody: &incBody})
	if err != nil {
		t.Fatalf("unauthenticated Query error: %v", err)
	}
	if unauthResp.StatusCode != http.StatusUnauthorized {
		t.Fatalf("unauthenticated IncludeBody query status = %d, want 401", unauthResp.StatusCode)
	}
	unauthorizedCount.Store(0)

	order := []harness.Harness{harness.HarnessClaudeCode, harness.HarnessAntigravity, harness.HarnessCodex}
	for _, h := range order {
		adapter, _ := harness.Lookup(h)
		sid := testSessionID(h)
		sec := sessionSecrets[sid]
		regResp, regErr := bc.RegisterSession(ctx, broker.RegisterParams{
			SessionID:     sPtr(sid),
			SessionSecret: sPtr(sec),
			Vendor:        adapter.CanonicalVendorLabel,
			Workspace:     root,
		})
		if regErr != nil || !regResp.IsSuccess() {
			t.Fatalf("register %s failed: err=%v status=%d", sid, regErr, regResp.StatusCode)
		}
	}

	const nonce = "relay-auth1234"
	hops := []struct {
		from string
		to   string
		body string
	}{
		{"claude-test", "agy-test", "RELAY " + nonce + ": claude-test"},
		{"agy-test", "codex-test", "RELAY " + nonce + ": claude-test -> agy-test"},
		{"codex-test", "claude-test", "RELAY " + nonce + ": claude-test -> agy-test -> codex-test"},
	}
	zeroTimeout := int64(0)
	for _, hop := range hops {
		fromSec := sessionSecrets[hop.from]
		toSec := sessionSecrets[hop.to]
		sendResp, sendErr := bc.SendMessage(ctx, broker.SendMessageParams{
			FromSession:   sPtr(hop.from),
			SessionSecret: sPtr(fromSec),
			ToSession:     sPtr(hop.to),
			Body:          hop.body,
		})
		if sendErr != nil || !sendResp.IsSuccess() {
			t.Fatalf("send %s->%s failed: err=%v status=%d", hop.from, hop.to, sendErr, sendResp.StatusCode)
		}
		waitResp, waitErr := bc.WaitForMessage(ctx, broker.WaitForMessageParams{
			SessionID:      sPtr(hop.to),
			SessionSecret:  sPtr(toSec),
			TimeoutSeconds: &zeroTimeout,
		})
		if waitErr != nil || !waitResp.IsSuccess() || len(waitResp.Data.Data.Messages) != 1 {
			t.Fatalf("wait %s failed: err=%v status=%d", hop.to, waitErr, waitResp.StatusCode)
		}
	}

	postSessions, err := readBrokerSessions(ctx, bc)
	if err != nil {
		t.Fatalf("readBrokerSessions: %v", err)
	}
	if len(postSessions) != 3 {
		t.Fatalf("readBrokerSessions len = %d, want 3", len(postSessions))
	}

	sessions, messages, err := readBrokerTelemetry(ctx, bc, sessionSecrets)
	if err != nil {
		t.Fatalf("readBrokerTelemetry: %v", err)
	}
	if got := unauthorizedCount.Load(); got != 0 {
		t.Fatalf("observed %d HTTP 401 responses during authenticated telemetry queries, want 0", got)
	}
	if len(sessions) != 3 || len(messages) != 3 {
		t.Fatalf("got %d sessions and %d messages, want 3 and 3", len(sessions), len(messages))
	}
	for i, hop := range hops {
		if messages[i].FromSession != hop.from || messages[i].ToSession != hop.to || messages[i].Body != hop.body {
			t.Fatalf("messages[%d] = %+v, want %s->%s %q", i, messages[i], hop.from, hop.to, hop.body)
		}
		if messages[i].DeliveryState != string(core.DeliveryStateDelivered) {
			t.Fatalf("messages[%d].DeliveryState = %q, want delivered", i, messages[i].DeliveryState)
		}
	}

	report, err := BuildBenchmarkReport(BenchmarkInputs{
		Nonce:       nonce,
		AgentsOrder: order,
		RunOutputs:  sampleRunOutputs(),
		Sessions:    sessions,
		Messages:    messages,
	})
	if err != nil {
		t.Fatalf("BuildBenchmarkReport from authenticated telemetry: %v", err)
	}
	if len(report.Hops) != 3 {
		t.Fatalf("report.Hops len = %d, want 3", len(report.Hops))
	}
}

func TestBuildHeadlessInvocationGrokStagingAndFlags(t *testing.T) {
	root := t.TempDir()
	workdir := t.TempDir()
	inv, err := buildHeadlessInvocation(harness.HarnessGrok, root, workdir, "http://127.0.0.1:7337/mcp", "ping peer", 60, false, true)
	if err != nil {
		t.Fatalf("buildHeadlessInvocation grok: %v", err)
	}
	wantArgs := []string{"--always-approve", "--continue", "-p", "ping peer"}
	if len(inv.Args) != len(wantArgs) {
		t.Fatalf("args = %v, want %v", inv.Args, wantArgs)
	}
	for i := range wantArgs {
		if inv.Args[i] != wantArgs[i] {
			t.Fatalf("args[%d] = %q, want %q", i, inv.Args[i], wantArgs[i])
		}
	}
	pluginJSON := inv.StagedFiles[workdir+"/.grok/plugins/agentelegraph-live-test/plugin.json"]
	if !strings.Contains(pluginJSON, `"mcpServers": "./mcp.json"`) {
		t.Fatalf("expected mcpServers override in staged plugin.json:\n%s", pluginJSON)
	}
	cfgTOML := inv.StagedFiles[workdir+"/.grok/config.toml"]
	if !strings.Contains(cfgTOML, `enabled = ["agentelegraph-live-test"]`) {
		t.Fatalf("expected [plugins].enabled in staged .grok/config.toml:\n%s", cfgTOML)
	}
}
