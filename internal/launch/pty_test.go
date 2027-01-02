package launch

import (
	"bytes"
	"context"
	"encoding/json"
	"flag"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/hooks"
)

// Accept --conversation in helper sub-invocations of this test binary so
// RunPtyLaunchWithOptions can exercise --conversation fallback end-to-end.
var _ = flag.String("conversation", "", "test helper conversation flag")

func TestPtyHelperProcess(t *testing.T) {
	mode := os.Getenv("AGENTELEGRAPH_PTY_TEST_HELPER")
	if mode == "" {
		return
	}
	switch mode {
	case "exit-no-banner":
		fmt.Println("terminated unexpectedly without exit footer")
		os.Exit(9)
	case "exit-zero-no-banner":
		fmt.Println("clean exit without exit footer")
		os.Exit(0)
	case "check-resume-token":
		fmt.Printf("RESUME_TOKEN=%q\n", os.Getenv(EnvLaunchResumeToken))
		os.Exit(0)
	}
}

func TestPtyStateMachineAndUserInputWatcher(t *testing.T) {
	// Single-line prompt is not wrapped in bracketed paste; multi-line is wrapped.
	if got := string(FormatPtyPromptPayload("hello")); got != "hello" {
		t.Fatalf("single-line payload = %q", got)
	}
	multi := string(FormatPtyPromptPayload("line1\nline2"))
	if !strings.HasPrefix(multi, bracketedPasteStart) || !strings.HasSuffix(multi, bracketedPasteEnd) {
		t.Fatalf("multi-line payload missing bracketed paste: %q", multi)
	}

	// UserInputWatcher ignores terminal startup responses (DA1, OSC 10, focus) and triggers on typing.
	w := NewUserInputWatcher()
	if w.Feed([]byte("\x1b[?1;2c\x1b]10;rgb:ffff/ffff/ffff\x07\x1b[I")) {
		t.Fatal("terminal startup protocol responses must not trigger UserInputWatcher")
	}
	if !w.Feed([]byte("a")) || !w.IsTriggered() {
		t.Fatal("printable keystroke must trigger UserInputWatcher")
	}

	// State machine: TUIReady -> WaitingMCP (starts fallback timer) -> MCPReady -> InjectPrompt.
	inj := &PtyPromptInjection{
		Prompt: "register me",
		Origin: PromptOriginAutoRegister,
	}
	p := PromptPhaseFromInjection(inj)
	c := NewCancelPhase(true)

	var effs []ptyEffect
	p, c, effs = stepPty(p, c, ptyEvent{kind: ptyEventTUIReady})
	if len(effs) != 1 || effs[0].kind != ptyEffectStartFallbackTimer {
		t.Fatalf("TUIReady effects = %+v, want StartFallbackTimer", effs)
	}
	p, c, effs = stepPty(p, c, ptyEvent{kind: ptyEventMCPReady})
	if len(effs) != 3 || effs[2].kind != ptyEffectInjectPrompt || effs[2].prompt != "register me" {
		t.Fatalf("MCPReady effects = %+v, want CancelFallbackTimer+AbortMCPPoller+InjectPrompt", effs)
	}

	// ExitBanner triggers single-shot cancel.
	_, c, effs = stepPty(p, c, ptyEvent{kind: ptyEventExitBanner, conversationID: "conv-1"})
	if !c.CancelledSession || len(effs) != 1 || effs[0].kind != ptyEffectTriggerCancel || effs[0].conversationID != "conv-1" {
		t.Fatalf("ExitBanner effects = %+v cancel=%+v", effs, c)
	}
}

func TestRunPtyLaunchExitBannerCancelsWaiterAndPropagatesExitCode(t *testing.T) {
	tmpDir := t.TempDir()
	stateDir := filepath.Join(tmpDir, "agy-state")
	releaseFile := filepath.Join(tmpDir, "released")

	// Seed conversation state so ResolveCancelCredentials resolves conv-hang-1 -> agy-hang-session.
	if _, err := hooks.RecordRegistrationCredentials(stateDir, "conv-hang-1", "agy-hang-session", "sec-hang-1", 1000); err != nil {
		t.Fatal(err)
	}

	var cancelCalled atomic.Int32
	var gotSessionID, gotSecret string
	var gotCleanExit bool
	brokerSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/waiters/cancel" {
			var body struct {
				SessionID     string `json:"session_id"`
				SessionSecret string `json:"session_secret"`
				CleanExit     bool   `json:"clean_exit"`
			}
			_ = json.NewDecoder(r.Body).Decode(&body)
			gotSessionID = body.SessionID
			gotSecret = body.SessionSecret
			gotCleanExit = body.CleanExit
			cancelCalled.Add(1)
			_ = os.WriteFile(releaseFile, []byte("ok"), 0o600)
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"cancelled":1}`))
			return
		}
		http.NotFound(w, r)
	}))
	defer brokerSrv.Close()

	addrPort, err := netip.ParseAddrPort(strings.TrimPrefix(brokerSrv.URL, "http://"))
	if err != nil {
		t.Fatal(err)
	}

	// Local hermetic mock agy script simulating inline noise + ANSI exit banner + hang until releaseFile.
	scriptPath := filepath.Join(tmpDir, "mock_agy.sh")
	script := `#!/bin/sh
set -eu
printf 'Assistant quoted: Resume with -c (or command below): inline\n'
printf '\033[2K\033[38;5;245mResume with -c '
printf '(or command below):\033[0m\n'
printf 'agy --conversation=conv-hang-1\n'
i=0
while [ ! -f "$MOCK_RELEASE_FILE" ]; do
  i=$((i + 1))
  if [ "$i" -ge 150 ]; then
    exit 99
  fi
  sleep 0.02
done
exit 7
`
	if err := os.WriteFile(scriptPath, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}

	var outBuf bytes.Buffer
	spec := LaunchSpec{
		Program: scriptPath,
		Env:     []EnvPair{{Key: "MOCK_RELEASE_FILE", Value: releaseFile}},
	}
	code, err := RunPtyLaunchWithOptions(
		context.Background(),
		spec,
		PtyCancelContext{
			BrokerAddr:  addrPort,
			Workspace:   tmpDir,
			SessionName: "fallback-name",
		},
		nil,
		PtyIOOptions{
			Stdin:    strings.NewReader(""),
			Stdout:   &outBuf,
			StateDir: stateDir,
		},
	)
	if err != nil {
		t.Fatalf("RunPtyLaunchWithOptions error: %v", err)
	}
	if code != 7 {
		t.Fatalf("exit code = %d, want 7 (output=%q)", code, outBuf.String())
	}
	if cancelCalled.Load() != 1 {
		t.Fatalf("cancelCalled = %d, want 1", cancelCalled.Load())
	}
	if gotSessionID != "agy-hang-session" || gotSecret != "sec-hang-1" || !gotCleanExit {
		t.Fatalf("unexpected cancel request: sid=%q secret=%q clean_exit=%v", gotSessionID, gotSecret, gotCleanExit)
	}
}

func TestRunPtyLaunchPromptInjectionAfterMCPReady(t *testing.T) {
	tmpDir := t.TempDir()
	outFile := filepath.Join(tmpDir, "received.txt")

	var listedCount atomic.Uint64
	listedCount.Store(3)

	brokerSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/healthz" {
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{
				"status":                 "ok",
				"mcp_tools_listed_count": listedCount.Load(),
			})
			return
		}
		http.NotFound(w, r)
	}))
	defer brokerSrv.Close()

	addrPort, err := netip.ParseAddrPort(strings.TrimPrefix(brokerSrv.URL, "http://"))
	if err != nil {
		t.Fatal(err)
	}

	// Simulate broker incrementing mcp_tools_listed_count shortly after launch.
	go func() {
		time.Sleep(150 * time.Millisecond)
		listedCount.Store(4)
	}()

	// Mock agy TUI emitting "? for shortcuts" then reading the injected prompt line.
	scriptPath := filepath.Join(tmpDir, "mock_agy_prompt.sh")
	script := `#!/bin/sh
set -eu
printf '\033[2m? for shortcuts\033[0m\n'
if IFS= read -r line; then
  printf '%s\n' "$line" > "$MOCK_OUT_FILE"
  exit 0
fi
exit 42
`
	if err := os.WriteFile(scriptPath, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}

	var outBuf bytes.Buffer
	code, err := RunPtyLaunchWithOptions(
		context.Background(),
		LaunchSpec{
			Program: scriptPath,
			Env:     []EnvPair{{Key: "MOCK_OUT_FILE", Value: outFile}},
		},
		PtyCancelContext{
			BrokerAddr:  addrPort,
			Workspace:   tmpDir,
			SessionName: "agy-prompt-test",
		},
		&PtyPromptInjection{
			Prompt:              "/agentelegraph register as \"agy-prompt-test\"",
			Origin:              PromptOriginAutoRegister,
			BaselineToolsListed: 3,
			FallbackTimeout:     2 * time.Second,
		},
		PtyIOOptions{
			Stdin:  strings.NewReader(""),
			Stdout: &outBuf,
		},
	)
	if err != nil {
		t.Fatalf("RunPtyLaunchWithOptions error: %v", err)
	}
	if code != 0 {
		t.Fatalf("exit code = %d, want 0", code)
	}
	received, err := os.ReadFile(outFile)
	if err != nil {
		t.Fatalf("failed to read received prompt: %v", err)
	}
	if !strings.Contains(string(received), `/agentelegraph register as "agy-prompt-test"`) {
		t.Fatalf("unexpected injected prompt: %q", string(received))
	}
}

func TestRunPtyLaunchNonBannerExitCancelsWaiters(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatalf("os.Executable: %v", err)
	}

	cases := []struct {
		name               string
		mode               string
		wantCode           int
		sessionID          string
		secret             string
		ctxSessionName     string
		conversationArg    string
		seedConversationID string
	}{
		{
			name:           "nonzero_crash_without_banner",
			mode:           "exit-no-banner",
			wantCode:       9,
			sessionID:      "agy-crash-session",
			secret:         "sec-crash-1",
			ctxSessionName: "agy-crash-session",
		},
		{
			name:           "clean_zero_exit_without_banner",
			mode:           "exit-zero-no-banner",
			wantCode:       0,
			sessionID:      "agy-clean-session",
			secret:         "sec-clean-1",
			ctxSessionName: "agy-clean-session",
		},
		{
			name:               "resumed_conversation_arg_without_banner_or_session_name",
			mode:               "exit-no-banner",
			wantCode:           9,
			sessionID:          "agy-resumed-session",
			secret:             "sec-resumed-1",
			ctxSessionName:     "",
			conversationArg:    "conv-resumed-no-banner",
			seedConversationID: "conv-resumed-no-banner",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			tmpDir := t.TempDir()
			stateDir := filepath.Join(tmpDir, "agy-state")
			if tc.seedConversationID != "" {
				if _, err := hooks.RecordRegistrationCredentials(
					stateDir,
					tc.seedConversationID,
					tc.sessionID,
					tc.secret,
					1000,
				); err != nil {
					t.Fatalf("RecordRegistrationCredentials: %v", err)
				}
			} else if _, err := client.SaveCredentialInDir(
				stateDir,
				harness.HarnessAntigravity,
				tc.sessionID,
				client.CredentialUpdate{
					SessionID:     tc.sessionID,
					SessionSecret: tc.secret,
					Vendor:        "antigravity",
				},
				1000,
			); err != nil {
				t.Fatalf("SaveCredentialInDir: %v", err)
			}

			var (
				mu           sync.Mutex
				cancelCount  int
				gotSessionID string
				gotSecret    string
				gotCleanExit bool
			)
			brokerSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.URL.Path == "/waiters/cancel" {
					var body struct {
						SessionID     string `json:"session_id"`
						SessionSecret string `json:"session_secret"`
						CleanExit     bool   `json:"clean_exit"`
					}
					_ = json.NewDecoder(r.Body).Decode(&body)
					mu.Lock()
					cancelCount++
					gotSessionID = body.SessionID
					gotSecret = body.SessionSecret
					gotCleanExit = body.CleanExit
					mu.Unlock()
					w.Header().Set("Content-Type", "application/json")
					_, _ = w.Write([]byte(`{"cancelled":1}`))
					return
				}
				http.NotFound(w, r)
			}))
			defer brokerSrv.Close()

			addrPort, err := netip.ParseAddrPort(strings.TrimPrefix(brokerSrv.URL, "http://"))
			if err != nil {
				t.Fatal(err)
			}

			args := []string{"-test.run=^TestPtyHelperProcess$"}
			if tc.conversationArg != "" {
				args = append([]string{"--conversation=" + tc.conversationArg}, args...)
			}
			var outBuf bytes.Buffer
			spec := LaunchSpec{
				Program: exe,
				Args:    args,
				Env:     []EnvPair{{Key: "AGENTELEGRAPH_PTY_TEST_HELPER", Value: tc.mode}},
			}
			code, err := RunPtyLaunchWithOptions(
				context.Background(),
				spec,
				PtyCancelContext{
					BrokerAddr:  addrPort,
					Workspace:   tmpDir,
					SessionName: tc.ctxSessionName,
				},
				nil,
				PtyIOOptions{
					Stdin:    strings.NewReader(""),
					Stdout:   &outBuf,
					StateDir: stateDir,
				},
			)
			if err != nil {
				t.Fatalf("RunPtyLaunchWithOptions error: %v", err)
			}
			if code != tc.wantCode {
				t.Fatalf("exit code = %d, want %d (output=%q)", code, tc.wantCode, outBuf.String())
			}

			mu.Lock()
			gotCount := cancelCount
			sid := gotSessionID
			sec := gotSecret
			clean := gotCleanExit
			mu.Unlock()
			if gotCount != 1 {
				t.Fatalf("cancelCount = %d, want 1", gotCount)
			}
			if sid != tc.sessionID || sec != tc.secret || !clean {
				t.Fatalf("cancel payload = (sid=%q secret=%q clean=%v), want (%q %q true)", sid, sec, clean, tc.sessionID, tc.secret)
			}
		})
	}
}

func TestExtractConversationArg(t *testing.T) {
	if got := extractConversationArg([]string{"--model", "fast", "--conversation=conv-1"}); got != "conv-1" {
		t.Fatalf("got %q, want conv-1", got)
	}
	if got := extractConversationArg([]string{"--conversation", "conv-2"}); got != "conv-2" {
		t.Fatalf("got %q, want conv-2", got)
	}
	if got := extractConversationArg([]string{"--conversation=conv-old", "--conversation", "conv-new"}); got != "conv-new" {
		t.Fatalf("last flag must win: got %q, want conv-new", got)
	}
	if got := extractConversationArg([]string{"--conversation=conv-1", "--", "--conversation=ignored"}); got != "conv-1" {
		t.Fatalf("got %q, want conv-1 before --", got)
	}
	if got := extractConversationArg([]string{"--", "--conversation=ignored"}); got != "" {
		t.Fatalf("got %q, want empty after --", got)
	}
}

func TestRunPtyLaunchScrubsInheritedResumeToken(t *testing.T) {
	exe, err := os.Executable()
	if err != nil {
		t.Fatalf("os.Executable: %v", err)
	}
	t.Setenv(EnvLaunchResumeToken, "stale-parent-resume-token")

	var outBuf bytes.Buffer
	spec := LaunchSpec{
		Program:   exe,
		Args:      []string{"-test.run=^TestPtyHelperProcess$"},
		Env:       []EnvPair{{Key: "AGENTELEGRAPH_PTY_TEST_HELPER", Value: "check-resume-token"}},
		EnvRemove: LaunchScrubEnvVars(harness.HarnessAntigravity, false),
	}
	code, err := RunPtyLaunchWithOptions(
		context.Background(),
		spec,
		PtyCancelContext{Workspace: t.TempDir()},
		nil,
		PtyIOOptions{
			Stdin:  strings.NewReader(""),
			Stdout: &outBuf,
		},
	)
	if err != nil {
		t.Fatalf("RunPtyLaunchWithOptions error: %v", err)
	}
	if code != 0 {
		t.Fatalf("exit code = %d, want 0", code)
	}
	if !strings.Contains(outBuf.String(), `RESUME_TOKEN=""`) {
		t.Fatalf("expected scrubbed resume token in PTY child output, got %q", outBuf.String())
	}
}
