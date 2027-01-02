package hooks

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

func TestHookDecisionEnvelopes(t *testing.T) {
	updated := AllowWithUpdatedInputDecision(map[string]any{"session_id": "my-session"})
	claudeJSON := updated.ToHookJSON(harness.HarnessClaudeCode)
	hso := claudeJSON["hookSpecificOutput"].(map[string]any)
	if hso["hookEventName"] != "PreToolUse" || hso["permissionDecision"] != "allow" {
		t.Fatalf("unexpected Claude PreToolUse envelope: %#v", claudeJSON)
	}
	if hso["updatedInput"].(map[string]any)["session_id"] != "my-session" {
		t.Fatalf("missing updatedInput: %#v", claudeJSON)
	}

	agyJSON := updated.ToHookJSON(harness.HarnessAntigravity)
	if agyJSON["decision"] != "allow" || agyJSON["overwrite"].(map[string]any)["session_id"] != "my-session" {
		t.Fatalf("unexpected Antigravity PreToolUse envelope: %#v", agyJSON)
	}

	deny := DenyDecision("mismatch")
	if deny.ToAntigravityPreToolUseJSON()["decision"] != "deny" || deny.ToAntigravityPreToolUseJSON()["reason"] != "mismatch" {
		t.Fatalf("unexpected Antigravity deny envelope: %#v", deny.ToAntigravityPreToolUseJSON())
	}
	if AllowDecision().ToPreToolUseJSON() != nil {
		t.Fatal("Claude plain Allow must return nil")
	}
}

func TestClaudeHooksPreRegisterPostRegisterSessionStartPromptSubmitAndPostWait(t *testing.T) {
	dir := t.TempDir()
	transcript := filepath.Join(dir, "transcript.jsonl")
	if err := os.WriteFile(transcript, []byte("{\"type\":\"custom-title\",\"customTitle\":\"claude-reviewer\"}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	secretsDir := filepath.Join(dir, "secrets")
	env := ClaudeHookEnv{
		LaunchMode: "on-demand",
		LaunchName: "claude-reviewer",
		SecretsDir: secretsDir,
	}

	// 1. SessionStart emits compact additionalContext.
	ssPayload, _ := json.Marshal(map[string]any{
		"session_id":      "claude-uuid-1",
		"transcript_path": transcript,
		"cwd":             "/work/repo",
	})
	ssOut := HandleClaudeSessionStart(context.Background(), string(ssPayload), env)
	if ssOut.MuxTitle != "claude-reviewer" || ssOut.HookOutput == nil {
		t.Fatalf("unexpected SessionStart outcome: %+v", ssOut)
	}

	// 2. PostRegister caches secret with 0o600 and surfaces unread_count > 0.
	innerReg, _ := json.Marshal(map[string]any{
		"session":        map[string]any{"session_id": "claude-reviewer"},
		"session_secret": "sec-abc-999",
		"mode":           "on-demand",
		"unread_count":   2,
	})
	postPayload, _ := json.Marshal(map[string]any{
		"session_id": "claude-uuid-1",
		"tool_name":  "mcp__agentelegraph__register",
		"tool_response": map[string]any{
			"content": []any{map[string]any{"type": "text", "text": string(innerReg)}},
		},
	})
	postOut := EvaluateClaudePostToolUse(string(postPayload), ClaudePostToolRegister, env, nil)
	if postOut == nil || postOut.RegisteredSessionID != "claude-reviewer" {
		t.Fatalf("unexpected PostRegister outcome: %+v", postOut)
	}
	if !strings.Contains(postOut.HookOutput["systemMessage"].(string), "2 unread messages") {
		t.Fatalf("expected unread reminder, got %v", postOut.HookOutput)
	}
	secretFile, _ := client.EntryPath(secretsDir, "claude-uuid-1")
	info, err := os.Stat(secretFile)
	if err != nil {
		t.Fatalf("stat secret file: %v", err)
	}
	if perm := info.Mode().Perm(); perm != 0o600 {
		t.Errorf("secret file perm = %#o, want 0600", perm)
	}

	// 3. PreRegister auto-populates missing fields and cached secret.
	prePayload, _ := json.Marshal(map[string]any{
		"session_id":      "claude-uuid-1",
		"cwd":             "/work/repo",
		"tool_name":       "mcp__agentelegraph__register",
		"tool_input":      map[string]any{},
		"transcript_path": transcript,
	})
	dec, err := EvaluateClaudePreRegister(string(prePayload), env)
	if err != nil {
		t.Fatalf("EvaluateClaudePreRegister: %v", err)
	}
	if dec.Kind != DecisionAllowWithUpdatedInput || dec.UpdatedInput["session_secret"] != "sec-abc-999" || dec.UpdatedInput["session_id"] != "claude-reviewer" {
		t.Fatalf("unexpected PreRegister decision: %+v", dec)
	}

	// 4. PreRegister denies mismatched session_id.
	badPayload, _ := json.Marshal(map[string]any{
		"session_id":      "claude-uuid-1",
		"tool_name":       "mcp__agentelegraph__register",
		"tool_input":      map[string]any{"session_id": "wrong-name"},
		"transcript_path": transcript,
	})
	badDec, err := EvaluateClaudePreRegister(string(badPayload), env)
	if err != nil || badDec.Kind != DecisionDeny {
		t.Fatalf("expected Deny on mismatch, got %+v (err=%v)", badDec, err)
	}

	// 5. PromptSubmit records timing for `/agentelegraph register`.
	timingDir := filepath.Join(dir, "timing")
	psPayload, _ := json.Marshal(map[string]any{
		"session_id": "claude-uuid-1",
		"cwd":        "/work/repo",
		"prompt":     `/agentelegraph register as "claude-reviewer"`,
	})
	psOut := HandleClaudePromptSubmit(context.Background(), string(psPayload), timingDir, env, 10_000)
	if !psOut.TimingRecorded {
		t.Fatal("expected timing to be recorded")
	}
	elapsed, ok := ConsumeRegisterTiming(timingDir, "/work/repo", "claude-reviewer", 12_500)
	if !ok || elapsed != 2_500 {
		t.Fatalf("expected elapsed 2500ms, got %d (ok=%v)", elapsed, ok)
	}

	// 6. PostWaitForMessage formats inbound card into systemMessage.
	waitPayload, _ := json.Marshal(map[string]any{
		"tool_name": "mcp__agentelegraph__wait",
		"tool_response": map[string]any{
			"timed_out": false,
			"messages": []any{
				map[string]any{
					"id":           3,
					"from_session": "agy-main",
					"thread_id":    "pr-42",
					"body":         "Checks passed",
				},
			},
		},
	})
	defaultFmt := display.DefaultDisplayFormat()
	waitOut := EvaluateClaudePostToolUse(string(waitPayload), ClaudePostToolDisplay, ClaudeHookEnv{}, &defaultFmt)
	if waitOut == nil || waitOut.HookOutput == nil || !strings.Contains(waitOut.HookOutput["systemMessage"].(string), "Checks passed") {
		t.Fatalf("unexpected PostWait output: %#v", waitOut)
	}
}

func TestAntigravityHooksDisplayQueuePreRegisterPostRegisterAndStop(t *testing.T) {
	dir := t.TempDir()
	stateDir := filepath.Join(dir, "antigravity")

	// 1. PostInvocation drains queued cards once (1.5.29+ uses metadata.user_markdown, <1.5.29 uses plain).
	if _, err := EnqueueDisplayCard(stateDir, "conv-1", "📤 ❯❯❯ 🤖·`peer`  🔖·`7`", 1_000); err != nil {
		t.Fatal(err)
	}
	piPayload := `{"conversationId":"conv-1","invocationNum":0}`
	out := HandleAntigravityPostInvocation(piPayload, stateDir, "", "cli-1.5.29")
	step := out["injectSteps"].([]any)[0].(map[string]any)["systemMessage"].(map[string]any)
	if step["systemMessage"] != "" || !strings.Contains(step["metadata"].(map[string]any)["user_markdown"].(string), "peer") {
		t.Fatalf("unexpected PostInvocation output: %#v", out)
	}
	// Second drain returns empty object {}.
	out2 := HandleAntigravityPostInvocation(piPayload, stateDir, "", "cli-1.5.29")
	if len(out2) != 0 {
		t.Fatalf("expected empty object on second drain, got %#v", out2)
	}

	// 2. PostRegister caches credentials with 0o600 and preserves title.
	if _, err := client.RecordConversationTitle(stateDir, "conv-2", "agy-worker", 1_000); err != nil {
		t.Fatal(err)
	}
	postPayload, _ := json.Marshal(map[string]any{
		"conversationId": "conv-2",
		"toolCall": map[string]any{
			"name": "call_mcp_tool",
			"args": map[string]any{
				"ServerName": "agentelegraph_broker",
				"ToolName":   "register",
				"Arguments":  map[string]any{"session_id": "agy-worker"},
			},
		},
		"toolResponse": map[string]any{
			"session":        map[string]any{"session_id": "agy-worker"},
			"session_secret": "sec-agy-123",
			"mode":           "listen",
		},
	})
	postOut := EvaluateAntigravityPostRegister(string(postPayload), stateDir, "", nil, "", 2_000)
	if postOut == nil || !postOut.Cached || postOut.RegisteredSessionID != "agy-worker" {
		t.Fatalf("unexpected Antigravity PostRegister: %+v", postOut)
	}

	// 3. PreRegister injects cached secret inside call_mcp_tool Arguments and enforces title parity.
	prePayload, _ := json.Marshal(map[string]any{
		"conversationId": "conv-2",
		"cwd":            "/work/repo",
		"toolCall": map[string]any{
			"name": "call_mcp_tool",
			"args": map[string]any{
				"ServerName": "agentelegraph_broker",
				"ToolName":   "send",
				"Arguments":  map[string]any{"to_session": "bob", "body": "hi"},
			},
		},
	})
	preOut, err := EvaluateAntigravityPreRegister(context.Background(), string(prePayload), nil, stateDir, "", AntigravityPreRegisterContext{}, 3_000)
	if err != nil {
		t.Fatalf("EvaluateAntigravityPreRegister: %v", err)
	}
	if preOut.Decision.Kind != DecisionAllowWithUpdatedInput {
		t.Fatalf("expected AllowWithUpdatedInput, got %+v", preOut)
	}
	inner := preOut.Decision.UpdatedInput["Arguments"].(map[string]any)
	if inner["from_session"] != "agy-worker" || inner["session_secret"] != "sec-agy-123" {
		t.Fatalf("unexpected call_mcp_tool overwrite Arguments: %#v", inner)
	}

	// 4. Stop guardrail decides continue for idle listen session and allow for listening/on-demand.
	tTrue := true
	tFalse := false
	elig := AntigravityStopPayload{
		ConversationID:     "conv-2",
		TerminationReason:  "NO_TOOL_CALL",
		FullyIdle:          &tTrue,
		ContinuationActive: &tFalse,
	}
	sid, _ := core.ParseSessionId("agy-worker")
	idleListen := &query.SessionQueryRow{
		SessionID: sid,
		Mode:      core.RegisterModeListen,
		Status:    core.RecipientStatusIdle,
	}
	cont := DecideAntigravityStopAction(true, elig, idleListen)
	if cont["decision"] != "continue" || cont["reason"] != ReparkContinueReason {
		t.Fatalf("expected continue decision, got %#v", cont)
	}
	if len(DecideAntigravityStopAction(false, elig, idleListen)) != 0 {
		t.Fatal("disabled Stop hook must allow")
	}
	activeListen := &query.SessionQueryRow{
		SessionID: sid,
		Mode:      core.RegisterModeListen,
		Status:    core.RecipientStatusListening,
	}
	if len(DecideAntigravityStopAction(true, elig, activeListen)) != 0 {
		t.Fatal("already listening session must allow")
	}
}

func TestCodexCheckRolloutFile(t *testing.T) {
	dir := t.TempDir()
	rollout := filepath.Join(dir, "rollout.jsonl")
	if err := os.WriteFile(rollout, []byte("{\"type\":\"session_meta\",\"payload\":{\"title\":\"codex-worker\"}}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if dec := CheckCodexRolloutFile(rollout, "codex-worker"); dec.Kind != DecisionAllow {
		t.Fatalf("expected Allow, got %+v", dec)
	}
	if dec := CheckCodexRolloutFile(rollout, "wrong"); dec.Kind != DecisionDeny {
		t.Fatalf("expected Deny, got %+v", dec)
	}
}

func TestRegisterTimingPreservesFreshRecordsUnderNegativeClockSkew(t *testing.T) {
	timingDir := t.TempDir()
	convA := "conv-a"
	convB := "conv-b"
	sidA := "peer-a"
	sidB := "peer-b"

	// Record a fresh timing file at StartedAtMs = 10_000.
	wrote, err := RecordRegisterTiming(timingDir, RegisterTimingRecord{
		StartedAtMs:    10_000,
		Workspace:      "/work/repo",
		SessionID:      &sidA,
		ConversationID: &convA,
	}, true)
	if err != nil || !wrote {
		t.Fatalf("initial RecordRegisterTiming: wrote=%v err=%v", wrote, err)
	}

	// Negative clock skew (nowMs < StartedAtMs) for another conversation must NOT delete conv-a's fresh record.
	wroteB, err := RecordRegisterTiming(timingDir, RegisterTimingRecord{
		StartedAtMs:    9_500,
		Workspace:      "/work/repo",
		SessionID:      &sidB,
		ConversationID: &convB,
	}, true)
	if err != nil || !wroteB {
		t.Fatalf("conv-b RecordRegisterTiming under negative skew: wrote=%v err=%v", wroteB, err)
	}

	// Negative clock skew for the SAME conversation deduplicates and preserves the existing record.
	wroteDup, err := RecordRegisterTiming(timingDir, RegisterTimingRecord{
		StartedAtMs:    9_800,
		Workspace:      "/work/repo",
		ConversationID: &convA,
	}, true)
	if err != nil || wroteDup {
		t.Fatalf("expected duplicate conv-a under negative skew to be skipped without deleting: wrote=%v err=%v", wroteDup, err)
	}

	// ConsumeRegisterTiming at nowMs < StartedAtMs also leaves the fresh record intact on disk.
	if _, ok := ConsumeRegisterTiming(timingDir, "/work/repo", "peer-a", 9_900); ok {
		t.Fatal("expected ConsumeRegisterTiming to defer future-skewed record without consuming")
	}

	// Once clock advances past StartedAtMs, conv-a's record is still intact and consumable.
	elapsed, ok := ConsumeRegisterTiming(timingDir, "/work/repo", "peer-a", 11_200)
	if !ok || elapsed != 1_200 {
		t.Fatalf("expected preserved record to be consumed with elapsed=1200, got elapsed=%d ok=%v", elapsed, ok)
	}

	// Genuinely expired records (> MaxRegisterTimingAgeMs) are still pruned.
	expiredConv := "conv-expired"
	if _, err := RecordRegisterTiming(timingDir, RegisterTimingRecord{
		StartedAtMs:    1_000,
		Workspace:      "/work/repo",
		ConversationID: &expiredConv,
	}, false); err != nil {
		t.Fatal(err)
	}
	if _, err := RecordRegisterTiming(timingDir, RegisterTimingRecord{
		StartedAtMs:    9_500 + MaxRegisterTimingAgeMs + 1,
		Workspace:      "/work/repo",
		ConversationID: &expiredConv,
	}, true); err != nil {
		t.Fatal(err)
	}
	entries, err := os.ReadDir(timingDir)
	if err != nil {
		t.Fatal(err)
	}
	// Both 1_000 and 9_500 (conv-b) are expired at 309_501, leaving only the freshly written expiredConv record.
	if len(entries) != 1 {
		t.Fatalf("expected expired timing files to be pruned leaving 1 fresh file, got %d", len(entries))
	}
}

func TestAntigravityPromptSubmitSingleConfigLoadAndAppDataDirPreservation(t *testing.T) {
	dir := t.TempDir()
	stateDir := filepath.Join(dir, "agy-state")
	timingDir := filepath.Join(dir, "agy-timing")

	regSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/sessions/register" {
			http.NotFound(w, r)
			return
		}
		var req struct {
			SessionID string `json:"session_id"`
			Mode      string `json:"mode"`
		}
		_ = json.NewDecoder(r.Body).Decode(&req)
		if req.Mode == "" {
			req.Mode = "on-demand"
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"session":        map[string]any{"session_id": req.SessionID, "vendor": "antigravity", "workspace": "/work/repo"},
			"session_secret": "sec-single-load",
			"mode":           req.Mode,
			"unread_count":   0,
			"active_peers":   []any{},
		})
	}))
	defer regSrv.Close()

	var loadCount atomic.Int32
	baseCfg, err := config.LoadShippedDefaults()
	if err != nil {
		t.Fatal(err)
	}
	baseCfg.Config.Hooks.AntigravityPreInvocationTerminate = true
	baseCfg.Config.Display.OutboundPrefix = "OUT>"

	t.Setenv(client.EnvAntigravityAppDataDir, "/tmp/agy-appdata-1")
	t.Setenv("ANTIGRAVITY_LS_VERSION", "cli-1.6.5")

	env := antigravityPromptSubmitEnvWithLoader(func() (*config.EffectiveConfig, bool) {
		loadCount.Add(1)
		cp := baseCfg
		return &cp, true
	})
	env.StateDir = stateDir
	env.TimingDir = timingDir
	env.BrokerBaseURL = regSrv.URL

	if loadCount.Load() != 1 {
		t.Fatalf("expected 1 config load in EnvFromEnv, got %d", loadCount.Load())
	}

	// Pre-seed a stale title to force the ClearStaleTitle branch (matched.SessionID != "" && !titleSynced).
	if _, err := client.RecordConversationTitle(stateDir, "conv-term", "stale-title", 1_000); err != nil {
		t.Fatal(err)
	}

	// 1. Terminated on-demand path must NOT trigger any extra config loads and must persist AppDataDir while clearing stale title.
	outTerm := HandleAntigravityPromptSubmit(
		context.Background(),
		`{"conversationId":"conv-term","cwd":"/work/repo","lastUserInput":"/agentelegraph register as \"fresh-peer\" on-demand"}`,
		env,
		2_000,
	)
	if !outTerm.PreRegistered || !outTerm.Terminated {
		t.Fatalf("expected terminated pre-registration, got %+v", outTerm)
	}
	if loadCount.Load() != 1 {
		t.Fatalf("expected config loader count to remain 1 after terminated PreInvocation, got %d", loadCount.Load())
	}
	st, ok := client.LoadConversationState(stateDir, "conv-term")
	if !ok || st == nil {
		t.Fatal("missing saved state for conv-term")
	}
	if st.Title != nil {
		t.Fatalf("expected stale title cleared, got %q", *st.Title)
	}
	if st.AppDataDir == nil || *st.AppDataDir != "/tmp/agy-appdata-1" {
		t.Fatalf("expected AppDataDir preserved on ClearStaleTitle path, got %+v", st.AppDataDir)
	}

	// 2. Non-terminated listen path must ALSO keep config loader count at 1.
	outListen := HandleAntigravityPromptSubmit(
		context.Background(),
		`{"conversationId":"conv-listen","cwd":"/work/repo","lastUserInput":"/agentelegraph register as \"listen-peer\" listen"}`,
		env,
		3_000,
	)
	if !outListen.PreRegistered || outListen.Terminated {
		t.Fatalf("expected non-terminated listen pre-registration, got %+v", outListen)
	}
	if loadCount.Load() != 1 {
		t.Fatalf("expected config loader count to remain 1 after non-terminated PreInvocation, got %d", loadCount.Load())
	}
}

func TestAntigravityPreInvocationWakeupSuppressionAndStepDedupe(t *testing.T) {
	dir := t.TempDir()
	stateDir := filepath.Join(dir, "agy-state")
	timingDir := filepath.Join(dir, "agy-timing")
	transcriptPath := filepath.Join(dir, "transcript.jsonl")

	var registerCalls atomic.Int32
	regSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/sessions/register" {
			http.NotFound(w, r)
			return
		}
		registerCalls.Add(1)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"session":        map[string]any{"session_id": "agy-peer", "vendor": "antigravity", "workspace": "/work/repo"},
			"session_secret": "sec-wakeup",
			"mode":           "listen",
			"unread_count":   0,
			"active_peers":   []any{},
		})
	}))
	defer regSrv.Close()

	listenMode := core.RegisterModeListen
	env := AntigravityPromptSubmitEnv{
		LaunchMode:    &listenMode,
		StateDir:      stateDir,
		TimingDir:     timingDir,
		BrokerBaseURL: regSrv.URL,
		AgyVersion:    "cli-1.6.5",
		AppDataDir:    "/tmp/agy-cli",
	}

	writeTranscript := func(lines ...string) {
		t.Helper()
		if err := os.WriteFile(transcriptPath, []byte(strings.Join(lines, "\n")+"\n"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	makePayload := func(prompt, tp string) string {
		m := map[string]any{
			"conversationId": "conv-wake",
			"cwd":            "/work/repo",
			"lastUserInput":  prompt,
			"invocationNum":  0,
		}
		if tp != "" {
			m["transcriptPath"] = tp
		}
		raw, _ := json.Marshal(m)
		return string(raw)
	}

	// 1. Real user turn at step_index 0 runs pre-registration and records LastHandledUserStepIndex = 0.
	writeTranscript(
		`{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT"}`,
	)
	out1 := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, transcriptPath), env, 10_000)
	if !out1.PreRegistered || registerCalls.Load() != 1 {
		t.Fatalf("expected initial user turn to pre-register once, got %+v calls=%d", out1, registerCalls.Load())
	}
	st, ok := client.LoadConversationState(stateDir, "conv-wake")
	if !ok || st.LastHandledUserStepIndex == nil || *st.LastHandledUserStepIndex != 0 {
		t.Fatalf("expected LastHandledUserStepIndex=0, got %+v", st)
	}

	// 2. >15s later, background-task wakeup appends SYSTEM_MESSAGE (+ trailing MODEL steps) with stale lastUserInput.
	//    Must skip pre-registration while still draining queued pending display cards!
	writeTranscript(
		`{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT"}`,
		`{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE"}`,
		`{"step_index":2,"source":"SYSTEM","type":"SYSTEM_MESSAGE"}`,
		`{"step_index":3,"source":"MODEL","type":"GENERIC"}`,
	)
	if _, err := EnqueueDisplayCard(stateDir, "conv-wake", "pending-wakeup-card", 35_000); err != nil {
		t.Fatal(err)
	}
	outWake := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, transcriptPath), env, 40_000)
	if outWake.PreRegistered || registerCalls.Load() != 1 {
		t.Fatalf("SYSTEM_MESSAGE wakeup must not re-register: out=%+v calls=%d", outWake, registerCalls.Load())
	}
	steps, ok := outWake.HookOutput["injectSteps"].([]any)
	if !ok || len(steps) != 1 {
		t.Fatalf("expected only pending display card in wakeup injectSteps, got %#v", outWake.HookOutput)
	}
	stepMsg := steps[0].(map[string]any)["systemMessage"].(map[string]any)
	if stepMsg["systemMessage"] != "" || stepMsg["metadata"].(map[string]any)["user_markdown"] != "pending-wakeup-card" {
		t.Fatalf("expected drained pending card only, got %#v", stepMsg)
	}

	// 3. >15s later, same USER_INPUT step_index=0 re-invoked (even after MODEL steps) must be suppressed.
	writeTranscript(
		`{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT"}`,
		`{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE"}`,
	)
	outSameStep := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, transcriptPath), env, 60_000)
	if outSameStep.PreRegistered || registerCalls.Load() != 1 || len(outSameStep.HookOutput) != 0 {
		t.Fatalf("same USER_INPUT step_index must be suppressed even >15s later: out=%+v calls=%d", outSameStep, registerCalls.Load())
	}

	// 4. Genuine consecutive user `/agentelegraph register` creates a new USER_INPUT with higher step_index=5 -> runs normally!
	writeTranscript(
		`{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT"}`,
		`{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE"}`,
		`{"step_index":5,"source":"USER_EXPLICIT","type":"USER_INPUT"}`,
	)
	outNewStep := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, transcriptPath), env, 61_000)
	if !outNewStep.PreRegistered || registerCalls.Load() != 2 {
		t.Fatalf("new USER_INPUT step_index=5 must run normally: out=%+v calls=%d", outNewStep, registerCalls.Load())
	}
	st2, _ := client.LoadConversationState(stateDir, "conv-wake")
	if st2.LastHandledUserStepIndex == nil || *st2.LastHandledUserStepIndex != 5 {
		t.Fatalf("expected LastHandledUserStepIndex=5, got %+v", st2)
	}

	// 5. Fallback without transcriptPath: 15s dedupe suppresses immediate duplicate,
	//    and a non-register prompt clears LastPromptHash/LastPromptAtMs (preserving AppDataDir/step index)
	//    so a subsequent register within 15s runs cleanly.
	outFallback1 := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, ""), env, 100_000)
	if !outFallback1.PreRegistered || registerCalls.Load() != 3 {
		t.Fatalf("fallback register 1 failed: out=%+v calls=%d", outFallback1, registerCalls.Load())
	}
	outFallbackDup := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, ""), env, 105_000)
	if outFallbackDup.PreRegistered || registerCalls.Load() != 3 {
		t.Fatalf("fallback duplicate within 15s must be suppressed: out=%+v calls=%d", outFallbackDup, registerCalls.Load())
	}
	outNormal := HandleAntigravityPromptSubmit(context.Background(), makePayload("summarize git diff", ""), env, 106_000)
	if outNormal.PreRegistered {
		t.Fatalf("non-register prompt must not pre-register: %+v", outNormal)
	}
	stAfterNormal, _ := client.LoadConversationState(stateDir, "conv-wake")
	if stAfterNormal.LastPromptHash != nil || stAfterNormal.LastPromptAtMs != nil {
		t.Fatalf("expected non-register prompt to clear prompt dedupe hash/ts, got %+v", stAfterNormal)
	}
	if stAfterNormal.AppDataDir == nil || *stAfterNormal.AppDataDir != "/tmp/agy-cli" || stAfterNormal.LastHandledUserStepIndex == nil || *stAfterNormal.LastHandledUserStepIndex != 5 {
		t.Fatalf("clearing prompt hash dropped AppDataDir or step index: %+v", stAfterNormal)
	}
	outFallback2 := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, ""), env, 107_000)
	if !outFallback2.PreRegistered || registerCalls.Load() != 4 {
		t.Fatalf("register after non-register prompt must run within 15s: out=%+v calls=%d", outFallback2, registerCalls.Load())
	}

	// 6. >64 KiB trailing MODEL line forces mid-line seek discard (offset > 0) and tail-window widening (64 KiB -> 256 KiB).
	largeModelStep := `{"step_index":10,"source":"MODEL","type":"GENERIC","content":"` + strings.Repeat("m", 80_000) + `"}`
	writeTranscript(
		`{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT"}`,
		`{"step_index":9,"source":"SYSTEM","type":"SYSTEM_MESSAGE"}`,
		largeModelStep,
	)
	if _, err := EnqueueDisplayCard(stateDir, "conv-wake", "wide-window-card", 120_000); err != nil {
		t.Fatal(err)
	}
	outWideWake := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, transcriptPath), env, 130_000)
	if outWideWake.PreRegistered || registerCalls.Load() != 4 {
		t.Fatalf("widened tail window must still detect SYSTEM_MESSAGE and skip register: out=%+v calls=%d", outWideWake, registerCalls.Load())
	}
	wideSteps, ok := outWideWake.HookOutput["injectSteps"].([]any)
	if !ok || len(wideSteps) != 1 {
		t.Fatalf("expected pending card drained on widened SYSTEM_MESSAGE wakeup, got %#v", outWideWake.HookOutput)
	}

	// Widened tail window also finds USER_INPUT behind >64 KiB trailing MODEL output and updates step index.
	writeTranscript(
		`{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT"}`,
		`{"step_index":12,"source":"USER_EXPLICIT","type":"USER_INPUT"}`,
		largeModelStep,
	)
	outWideUser := HandleAntigravityPromptSubmit(context.Background(), makePayload(`/agentelegraph register as "agy-peer"`, transcriptPath), env, 150_000)
	if !outWideUser.PreRegistered || registerCalls.Load() != 5 {
		t.Fatalf("widened tail window must detect higher USER_INPUT step_index=12: out=%+v calls=%d", outWideUser, registerCalls.Load())
	}
	stWide, _ := client.LoadConversationState(stateDir, "conv-wake")
	if stWide.LastHandledUserStepIndex == nil || *stWide.LastHandledUserStepIndex != 12 {
		t.Fatalf("expected LastHandledUserStepIndex=12 after widened scan, got %+v", stWide)
	}
}

func TestClaudePostToolUseSharedHandlerAllTools(t *testing.T) {
	defaultFmt := display.DefaultDisplayFormat()
	neverFmt := defaultFmt
	neverFmt.ProgrammaticRender = display.ProgrammaticRenderNever

	// 1. send with echo_rendered: false emits confirmation; echo_rendered: true suppresses.
	sendFalse := `{"tool_name":"mcp__agentelegraph__send","tool_response":{"echo_rendered":false,"message":{"id":10,"from_session":"alice","to_session":"bob","body":"ping"}}}`
	outSend := EvaluateClaudePostToolUse(sendFalse, ClaudePostToolDisplay, ClaudeHookEnv{}, &defaultFmt)
	if outSend == nil || outSend.HookOutput == nil || !strings.Contains(outSend.HookOutput["systemMessage"].(string), "bob") {
		t.Fatalf("expected send confirmation card, got %+v", outSend)
	}
	sendTrue := `{"tool_name":"mcp__agentelegraph__send","tool_response":{"echo_rendered":true,"message":{"id":10,"from_session":"alice","to_session":"bob","body":"ping"}}}`
	if out := EvaluateClaudePostToolUse(sendTrue, ClaudePostToolDisplay, ClaudeHookEnv{}, &defaultFmt); out != nil {
		t.Fatalf("expected nil when send echo_rendered=true, got %+v", out)
	}

	// 2. ack suppresses when ProgrammaticRender == never and emits otherwise.
	ackPayload := `{"tool_name":"mcp__agentelegraph__ack","tool_response":{"echo_rendered":false,"message":{"id":11,"from_session":"alice","to_session":"bob","ack_state":"finished"}}}`
	if out := EvaluateClaudePostToolUse(ackPayload, ClaudePostToolDisplay, ClaudeHookEnv{}, &neverFmt); out != nil {
		t.Fatalf("expected nil for ack under programmatic_render=never, got %+v", out)
	}
	if out := EvaluateClaudePostToolUse(ackPayload, ClaudePostToolDisplay, ClaudeHookEnv{}, &defaultFmt); out == nil || out.HookOutput == nil {
		t.Fatalf("expected ack card under default display format, got %+v", out)
	}

	// 3. register tool under display mode returns nil (handled by ClaudePostToolRegister mode).
	regPayload := `{"tool_name":"mcp__agentelegraph__register","tool_response":{"session":{"session_id":"alice"},"session_secret":"sec-1"}}`
	if out := EvaluateClaudePostToolUse(regPayload, ClaudePostToolDisplay, ClaudeHookEnv{}, &defaultFmt); out != nil {
		t.Fatalf("expected display mode to ignore register tool, got %+v", out)
	}
}
