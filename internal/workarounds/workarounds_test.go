package workarounds

import (
	"bufio"
	"bytes"
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestParseSemverTripleAndUserMarkdownGate(t *testing.T) {
	cases := []struct {
		raw  string
		want SemverTriple
		ok   bool
	}{
		{"1.5.26", SemverTriple{1, 5, 26}, true},
		{"cli-1.5.26", SemverTriple{1, 5, 26}, true},
		{"cli-1.5.29-rc.1", SemverTriple{1, 5, 29}, true},
		{"agy 1.5.29 (abc123)", SemverTriple{1, 5, 29}, true},
		{"v1.6.0-rc.1", SemverTriple{1, 6, 0}, true},
		{"1.5.26,5842117080252416", SemverTriple{1, 5, 26}, true},
		{"1.5", SemverTriple{}, false},
		{"unknown", SemverTriple{}, false},
		{"", SemverTriple{}, false},
	}
	for _, tc := range cases {
		got, ok := ParseSemverTriple(tc.raw)
		if ok != tc.ok || got != tc.want {
			t.Errorf("ParseSemverTriple(%q) = (%+v, %v), want (%+v, %v)", tc.raw, got, ok, tc.want, tc.ok)
		}
	}

	if IsUserMarkdownSafe("") || IsUserMarkdownSafe("unknown") || IsUserMarkdownSafe("cli-1.5.26") || IsUserMarkdownSafe("1.5.28") {
		t.Fatal("expected pre-1.5.29 / unknown versions to be unsafe")
	}
	if !IsUserMarkdownSafe("cli-1.5.29") || !IsUserMarkdownSafe("1.5.29") || !IsUserMarkdownSafe("1.6.0") {
		t.Fatal("expected >= 1.5.29 versions to be safe")
	}

	v, ok := DetectAgyVersionWith(func(k string) (string, bool) {
		if k == EnvAntigravityLSVersion {
			return "  cli-1.5.26  ", true
		}
		return "", false
	})
	if !ok || v != "cli-1.5.26" {
		t.Fatalf("DetectAgyVersionWith = (%q, %v), want (cli-1.5.26, true)", v, ok)
	}
}

func TestScreenDetectorsAndTrustPromptStateMachine(t *testing.T) {
	if !DetectExitBanner("\x1b[32mResume with -c (or command below):\x1b[0m\r\n") {
		t.Fatal("expected exit banner to be detected")
	}
	if !DetectToolMissingResponse("CANARY_TOOL_MISSING") {
		t.Fatal("expected CANARY_TOOL_MISSING to be detected")
	}
	if got := DetectAuthOrNetworkError("Please sign in with OAuth"); got != "oauth-login-required" {
		t.Fatalf("DetectAuthOrNetworkError = %q, want oauth-login-required", got)
	}
	if !DetectProtobufPanicOrHookError("hook panicked: type mismatch: cannot convert string to message") {
		t.Fatal("expected protobuf panic to be detected")
	}
	if !DetectToolTimeoutError("MCP error -32001: Request timed out") {
		t.Fatal("expected tool timeout error to be detected")
	}

	pane := &fakeTrustPane{screen: "Loading..."}
	state, confirmed := PollProjectTrustPromptPane(TrustPromptPending, pane, "t:0.0")
	if state != TrustPromptPending || confirmed || pane.captures != 1 || len(pane.enters) != 0 {
		t.Fatalf("unexpected pending state: state=%v confirmed=%v captures=%d enters=%v", state, confirmed, pane.captures, pane.enters)
	}

	pane.screen = "\x1b[36mDo you trust the contents of this project?\x1b[0m"
	state, confirmed = PollProjectTrustPromptPane(state, pane, "t:0.0")
	if state != TrustPromptConfirmed || !confirmed || pane.captures != 2 || len(pane.enters) != 1 {
		t.Fatalf("unexpected confirmed state: state=%v confirmed=%v captures=%d enters=%v", state, confirmed, pane.captures, pane.enters)
	}

	state, confirmed = PollProjectTrustPromptPane(state, pane, "t:0.0")
	if state != TrustPromptConfirmed || confirmed || pane.captures != 2 || len(pane.enters) != 1 {
		t.Fatalf("expected confirmed state to skip further captures/enters")
	}
}

type fakeTrustPane struct {
	screen   string
	captures int
	enters   []string
}

func (f *fakeTrustPane) CapturePane(_ string) string {
	f.captures++
	return f.screen
}

func (f *fakeTrustPane) SendEnter(target string) {
	f.enters = append(f.enters, target)
}

func TestExitHangStageAndAllThreeVerdictExitCodes(t *testing.T) {
	s := ExitHangStage{Kind: ExitHangWaitingForParkedTool}
	s = s.Advance(ExitHangEvent{Kind: ExitHangEventParkedToolCalled})
	if s.Kind != ExitHangAwaitingExitBanner {
		t.Fatalf("expected AwaitingExitBanner, got %v", s.Kind)
	}
	s = s.Advance(ExitHangEvent{Kind: ExitHangEventBannerSeen, PaneDead: false})
	if s.Kind != ExitHangAwaitingCleanExit {
		t.Fatalf("expected AwaitingCleanExit, got %v", s.Kind)
	}
	hung := s.Advance(ExitHangEvent{Kind: ExitHangEventStageTimedOut})
	if hung.Kind != ExitHangFinished || hung.Terminal.Kind != ExitHangTerminalHungAfterBanner {
		t.Fatalf("expected HungAfterBanner, got %+v", hung)
	}

	stillBroken := ClassifyExitHang(hung.Terminal, true, true, CancelSignals{}, "")
	if stillBroken.Status != StatusStillBroken {
		t.Fatalf("expected still-broken, got %s", stillBroken.Status)
	}

	fixed := ClassifyExitHang(
		ExitHangTerminal{Kind: ExitHangTerminalExitedAfterBanner},
		true, true, CancelSignals{DeleteMCPSeen: true}, "",
	)
	if fixed.Status != StatusFixed {
		t.Fatalf("expected fixed, got %s", fixed.Status)
	}

	inconclusive := ClassifyExitHang(
		ExitHangTerminal{Kind: ExitHangTerminalNeverParked},
		false, false, CancelSignals{}, "oauth-login-required",
	)
	if inconclusive.Status != StatusInconclusive {
		t.Fatalf("expected inconclusive, got %s", inconclusive.Status)
	}

	// Exact 3-state exit codes: 0 still-broken, 1 fixed, 2 inconclusive.
	if st, code := AggregateVerdict([]ProbeResult{stillBroken}); st != StatusStillBroken || code != 0 {
		t.Fatalf("AggregateVerdict(stillBroken) = (%s, %d), want (still-broken, 0)", st, code)
	}
	if st, code := AggregateVerdict([]ProbeResult{stillBroken, fixed}); st != StatusFixed || code != 1 {
		t.Fatalf("AggregateVerdict(stillBroken+fixed) = (%s, %d), want (fixed, 1)", st, code)
	}
	if st, code := AggregateVerdict([]ProbeResult{stillBroken, inconclusive}); st != StatusInconclusive || code != 2 {
		t.Fatalf("AggregateVerdict(stillBroken+inc) = (%s, %d), want (inconclusive, 2)", st, code)
	}
	if st, code := AggregateVerdict(nil); st != StatusInconclusive || code != 2 {
		t.Fatalf("AggregateVerdict(nil) = (%s, %d), want (inconclusive, 2)", st, code)
	}

	rep := BuildFinalReport("/opt/homebrew/bin/agy", "1.6.0", []ProbeResult{stillBroken, fixed})
	if rep.ExitCode != 1 || len(rep.RetireableWorkarounds) != 1 || rep.RetireableWorkarounds[0].PRRef != "PR #49" {
		t.Fatalf("unexpected final report: %+v", rep)
	}
	if human := FormatFinalHuman(rep); !strings.Contains(human, "retireable workarounds:") {
		t.Fatalf("expected retireable workarounds section in human report:\n%s", human)
	}
}

func TestRemainingProbeClassifiers(t *testing.T) {
	// turn1-mcp-race
	if r := ClassifyTurn1MCPRace(Turn1RaceObservation{ToolsListRequested: true, ToolMissingReported: true}); r.Status != StatusStillBroken {
		t.Fatalf("turn1 still-broken got %s", r.Status)
	}
	if r := ClassifyTurn1MCPRace(Turn1RaceObservation{ToolsListRequested: true, ProbeToolCalledTurn1: true}); r.Status != StatusFixed {
		t.Fatalf("turn1 fixed got %s", r.Status)
	}
	if r := ClassifyTurn1MCPRace(Turn1RaceObservation{ToolsListRequested: false}); r.Status != StatusInconclusive {
		t.Fatalf("turn1 inconclusive got %s", r.Status)
	}

	// hook-conversation-service-env
	ls, csrf, conv := ParseHookEnvProbeOutput("ls_address=1\ncsrf_token=1\nconversation_id=1\n")
	if !ls || !csrf || !conv {
		t.Fatalf("ParseHookEnvProbeOutput = (%v, %v, %v)", ls, csrf, conv)
	}
	if r := ClassifyHookConversationServiceEnv(HookConversationServiceEnvObservation{SessionStartFired: true, HasLSAddress: true, HasCSRFToken: true}); r.Status != StatusFixed {
		t.Fatalf("hook-env fixed got %s", r.Status)
	}
	if r := ClassifyHookConversationServiceEnv(HookConversationServiceEnvObservation{SessionStartFired: true}); r.Status != StatusStillBroken {
		t.Fatalf("hook-env still-broken got %s", r.Status)
	}

	// pre-tool-use-overwrite
	if r := ClassifyPreToolUseOverwrite(PreToolUseOverwriteObservation{PreToolUseFired: true, ToolCalled: true, OverwriteApplied: true}); r.Status != StatusFixed {
		t.Fatalf("overwrite fixed got %s", r.Status)
	}
	if r := ClassifyPreToolUseOverwrite(PreToolUseOverwriteObservation{PreToolUseFired: true, ToolCalled: true, OverwriteApplied: false}); r.Status != StatusStillBroken {
		t.Fatalf("overwrite still-broken got %s", r.Status)
	}

	// hook-user-markdown & pre-invocation-terminate-user-markdown
	if r := ClassifyHookUserMarkdown(HookUserMarkdownObservation{HookFired: true, UserMarkdownRendered: true}); r.Status != StatusFixed {
		t.Fatalf("hook-user-markdown fixed got %s", r.Status)
	}
	if r := ClassifyHookUserMarkdown(HookUserMarkdownObservation{HookFired: true, PanicOrErrorSeen: true}); r.Status != StatusStillBroken {
		t.Fatalf("hook-user-markdown panic got %s", r.Status)
	}
	if r := ClassifyPreInvocationTerminateUserMarkdown(PreInvocationTerminateUserMarkdownObservation{PreInvocationFired: true, UserMarkdownRendered: true}); r.Status != StatusFixed {
		t.Fatalf("pre-inv-terminate fixed got %s", r.Status)
	}
	if r := ClassifyPreInvocationTerminateUserMarkdown(PreInvocationTerminateUserMarkdownObservation{PreInvocationFired: true, LLMFallbackExecuted: true}); r.Status != StatusStillBroken {
		t.Fatalf("pre-inv-terminate fallback got %s", r.Status)
	}

	// mcp-push-channel-capability
	capName := DetectPushChannelCapability(map[string]any{"experimental": map[string]any{"antigravity/channel": map[string]any{}}})
	if capName != "experimental.antigravity/channel" {
		t.Fatalf("DetectPushChannelCapability = %q", capName)
	}
	if r := ClassifyMCPPushChannelCapability(MCPPushChannelCapabilityObservation{InitializeSeen: true, AdvertisedPushCapability: &capName}); r.Status != StatusFixed {
		t.Fatalf("push-channel fixed got %s", r.Status)
	}
	if r := ClassifyMCPPushChannelCapability(MCPPushChannelCapabilityObservation{InitializeSeen: true}); r.Status != StatusStillBroken {
		t.Fatalf("push-channel still-broken got %s", r.Status)
	}

	// sidecar-agentapi-availability
	if r := ClassifySidecarAgentapiAvailability(SidecarAgentapiAvailabilityObservation{ThrowawaySidecarManifestValid: true, AgyHelpInspected: true}); r.Status != StatusStillBroken {
		t.Fatalf("sidecar still-broken got %s", r.Status)
	}
	if r := ClassifySidecarAgentapiAvailability(SidecarAgentapiAvailabilityObservation{ThrowawaySidecarManifestValid: true, AgentapiOnPath: true, AgentapiSendMessageSupported: true}); r.Status != StatusFixed {
		t.Fatalf("sidecar fixed got %s", r.Status)
	}

	// stdio-background-hints
	ev := ParseStdioMockLog("initialize=1\ntools_list=1\nparked_tool_called=1\nstdin_eof_seen=1\n")
	if !ev.InitializeSeen || !ev.ToolsListSeen || !ev.ParkedToolCalled || !ev.StdinEOFSeen {
		t.Fatalf("unexpected ParseStdioMockLog: %+v", ev)
	}
	if r := ClassifyStdioBackgroundHints(StdioBackgroundHintsObservation{
		InitializeSeen: true, ToolsListSeen: true, ParkedToolCalled: true, BackgroundAckSeen: true, StdinEOFSeen: true,
	}); r.Status != StatusFixed {
		t.Fatalf("stdio-bg fixed got %s", r.Status)
	}
	if r := ClassifyStdioBackgroundHints(StdioBackgroundHintsObservation{
		InitializeSeen: true, ToolsListSeen: true, ParkedToolCalled: true, TimeoutErrorSeen: true,
	}); r.Status != StatusStillBroken {
		t.Fatalf("stdio-bg timeout got %s", r.Status)
	}
}

func TestMockServerHTTPAndSSE(t *testing.T) {
	srv, err := StartMockServer(ProbeExitHang, 0)
	if err != nil {
		t.Fatalf("StartMockServer: %v", err)
	}
	defer srv.Stop()

	base := fmt.Sprintf("http://127.0.0.1:%d", srv.Port)
	client := &http.Client{Timeout: 5 * time.Second}

	postJSON := func(body any) map[string]any {
		t.Helper()
		raw, _ := json.Marshal(body)
		resp, err := client.Post(base+"/mcp", "application/json", bytes.NewReader(raw))
		if err != nil {
			t.Fatalf("POST /mcp: %v", err)
		}
		defer func() { _ = resp.Body.Close() }()
		var out map[string]any
		if err := json.NewDecoder(resp.Body).Decode(&out); err != nil {
			t.Fatalf("decode response: %v", err)
		}
		return out
	}

	initResp := postJSON(map[string]any{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": map[string]any{}})
	if initResp["result"] == nil {
		t.Fatalf("expected initialize result, got %+v", initResp)
	}

	doneCh := make(chan map[string]any, 1)
	go func() {
		doneCh <- postJSON(map[string]any{
			"jsonrpc": "2.0",
			"id":      2,
			"method":  "tools/call",
			"params":  map[string]any{"name": CanaryParkTool, "arguments": map[string]any{"label": "test"}},
		})
	}()

	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) && !srv.State.ParkedToolCalled.Load() {
		time.Sleep(15 * time.Millisecond)
	}
	if !srv.State.ParkedToolCalled.Load() {
		t.Fatal("canary_park was not called")
	}

	req, _ := http.NewRequest(http.MethodDelete, base+"/mcp", nil)
	delResp, err := client.Do(req)
	if err != nil {
		t.Fatalf("DELETE /mcp: %v", err)
	}
	_ = delResp.Body.Close()

	select {
	case res := <-doneCh:
		if res["result"] == nil {
			t.Fatalf("expected released result, got %+v", res)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for canary_park release")
	}
	if !srv.State.DeleteMCPSeen.Load() {
		t.Fatal("expected DeleteMCPSeen")
	}
}

func TestInternalStdioMockServer(t *testing.T) {
	logPath := filepath.Join(t.TempDir(), "stdio.log")
	in := strings.Join([]string{
		`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}`,
		`{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}`,
		`{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"canary_park","arguments":{"label":"t"}}}`,
		`{"jsonrpc":"2.0","method":"notifications/cancelled"}`,
	}, "\n") + "\n"
	var out bytes.Buffer
	code := RunInternalStdioMockServer(strings.NewReader(in), &out, logPath)
	if code != 0 {
		t.Fatalf("exit code = %d, want 0", code)
	}
	scanner := bufio.NewScanner(&out)
	lines := 0
	for scanner.Scan() {
		lines++
	}
	if lines != 3 {
		t.Fatalf("expected 3 JSON-RPC replies, got %d:\n%s", lines, out.String())
	}
	rawLog, err := os.ReadFile(logPath)
	if err != nil {
		t.Fatalf("read log: %v", err)
	}
	ev := ParseStdioMockLog(string(rawLog))
	if !ev.InitializeSeen || !ev.ToolsListSeen || !ev.ParkedToolCalled || !ev.CancelNotificationSeen || !ev.StdinEOFSeen {
		t.Fatalf("unexpected stdio events: %+v", ev)
	}
}

func TestResolveBareAgyBinInSkipsWrapper(t *testing.T) {
	root := t.TempDir()
	wrapperDir := filepath.Join(root, "wrapper")
	realDir := filepath.Join(root, "real")
	if err := os.MkdirAll(wrapperDir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(realDir, 0o755); err != nil {
		t.Fatal(err)
	}
	wrapper := filepath.Join(wrapperDir, "agy")
	realBin := filepath.Join(realDir, "agy")
	if err := os.WriteFile(wrapper, []byte("#!/bin/sh\nexec agentelegraph launch agy \"$@\"\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(realBin, []byte("#!/bin/sh\necho real-agy\n"), 0o755); err != nil {
		t.Fatal(err)
	}

	got := ResolveBareAgyBinIn(wrapperDir+string(os.PathListSeparator)+realDir, "")
	if got != realBin {
		t.Fatalf("got %q, want %q", got, realBin)
	}
	gotFallback := ResolveBareAgyBinIn(wrapperDir, "")
	if gotFallback != wrapper {
		t.Fatalf("got %q, want %q", gotFallback, wrapper)
	}
}
