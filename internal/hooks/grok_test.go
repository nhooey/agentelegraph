package hooks

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

func writeGrokSummaryFixture(t *testing.T, groupDir, sessionID, summaryJSON string, withUpdates bool) string {
	t.Helper()
	sessionDir := filepath.Join(groupDir, sessionID)
	if err := os.MkdirAll(sessionDir, 0o755); err != nil {
		t.Fatalf("mkdir session dir: %v", err)
	}
	if err := os.WriteFile(filepath.Join(sessionDir, "summary.json"), []byte(summaryJSON), 0o600); err != nil {
		t.Fatalf("write summary.json: %v", err)
	}
	if withUpdates {
		if err := os.WriteFile(filepath.Join(sessionDir, "updates.jsonl"), []byte("{}\n"), 0o600); err != nil {
			t.Fatalf("write updates.jsonl: %v", err)
		}
	}
	return sessionDir
}

func TestResolveGrokSessionFilesDirectAndHashedFallback(t *testing.T) {
	grokHome := t.TempDir()
	cwd := "/workspace/my-repo"
	sessionID := "550e8400-e29b-41d4-a716-446655440000"

	// 1. Direct URL-encoded cwd lookup with manual title.
	directGroup := filepath.Join(grokHome, "sessions", EncodeGrokSessionCwd(cwd))
	directDir := writeGrokSummaryFixture(
		t,
		directGroup,
		sessionID,
		`{"generated_title":"grok-worker","title_is_manual":true,"info":{"cwd":"/workspace/my-repo"}}`,
		true,
	)

	files, err := ResolveGrokSessionFiles(grokHome, cwd, sessionID)
	if err != nil {
		t.Fatalf("ResolveGrokSessionFiles direct: %v", err)
	}
	if files.ManualTitle != "grok-worker" {
		t.Fatalf("ManualTitle = %q, want %q", files.ManualTitle, "grok-worker")
	}
	if files.TranscriptPath != filepath.Join(directDir, "updates.jsonl") {
		t.Fatalf("TranscriptPath = %q, want updates.jsonl", files.TranscriptPath)
	}

	// 2. >255-byte slug+hash fallback directory with .cwd marker.
	longCwd := "/" + strings.Repeat("segment/", 40) + "repo"
	longSID := "660e8400-e29b-41d4-a716-446655440001"
	hashedGroup := filepath.Join(grokHome, "sessions", "repo-abcdef0123456789")
	if err := os.MkdirAll(hashedGroup, 0o755); err != nil {
		t.Fatalf("mkdir hashed group: %v", err)
	}
	if err := os.WriteFile(filepath.Join(hashedGroup, ".cwd"), []byte(longCwd+"\n"), 0o600); err != nil {
		t.Fatalf("write .cwd: %v", err)
	}
	writeGrokSummaryFixture(
		t,
		hashedGroup,
		longSID,
		`{"generated_title":"long-path-grok","title_is_manual":true}`,
		false,
	)

	fallbackFiles, err := ResolveGrokSessionFiles(grokHome, longCwd, longSID)
	if err != nil {
		t.Fatalf("ResolveGrokSessionFiles fallback: %v", err)
	}
	if fallbackFiles.ManualTitle != "long-path-grok" {
		t.Fatalf("fallback ManualTitle = %q, want %q", fallbackFiles.ManualTitle, "long-path-grok")
	}

	// 3. Auto-generated title (title_is_manual=false) must not be treated as manual /rename title.
	autoSID := "770e8400-e29b-41d4-a716-446655440002"
	writeGrokSummaryFixture(
		t,
		directGroup,
		autoSID,
		`{"generated_title":"Help me fix tests","title_is_manual":false}`,
		false,
	)
	autoFiles, err := ResolveGrokSessionFiles(grokHome, cwd, autoSID)
	if err != nil {
		t.Fatalf("ResolveGrokSessionFiles auto: %v", err)
	}
	if autoFiles.ManualTitle != "" {
		t.Fatalf("expected empty ManualTitle when title_is_manual=false, got %q", autoFiles.ManualTitle)
	}

	// 4. Path traversal in sessionID or cwd ("..") is rejected safely.
	traversalFiles, err := ResolveGrokSessionFiles(grokHome, cwd, "../escape")
	if err != nil || traversalFiles.SummaryPath != "" {
		t.Fatalf("expected empty result for traversal sessionID, got %+v err=%v", traversalFiles, err)
	}
	cwdTraversalFiles, err := ResolveGrokSessionFiles(grokHome, "..", sessionID)
	if err != nil || cwdTraversalFiles.SummaryPath != filepath.Join(directDir, "summary.json") {
		t.Fatalf("cwd '..' must not escape sessions root (should fall back cleanly): %+v err=%v", cwdTraversalFiles, err)
	}
}

func TestEvaluateGrokPreToolUseDualCaseAndSixTools(t *testing.T) {
	grokHome := t.TempDir()
	stateDir := t.TempDir()
	cwd := "/workspace/demo"
	nativeSID := "grok-native-123"
	groupDir := filepath.Join(grokHome, "sessions", EncodeGrokSessionCwd(cwd))
	sessionDir := writeGrokSummaryFixture(
		t,
		groupDir,
		nativeSID,
		`{"generated_title":"grok-dev","title_is_manual":true}`,
		true,
	)

	if _, err := client.SaveCredentialInDir(stateDir, harness.HarnessGrok, nativeSID, client.CredentialUpdate{
		SessionID:     "grok-dev",
		SessionSecret: "sec_grok_123",
		Vendor:        "grok",
		Mode:          "on-demand",
		Workspace:     cwd,
	}, 1000); err != nil {
		t.Fatalf("SaveCredentialInDir: %v", err)
	}

	env := GrokHookEnv{
		LaunchMode:  "on-demand",
		StateDir:    stateDir,
		GrokHome:    grokHome,
		MuxMetadata: map[string]string{"tmux_pane": "%42"},
	}

	// 1. camelCase payload on native grok tool name (agentelegraph__register).
	regPayload := `{
		"hookEventName": "pre_tool_use",
		"sessionId": "grok-native-123",
		"cwd": "/workspace/demo",
		"toolName": "agentelegraph__register",
		"toolInput": {}
	}`
	dec, err := EvaluateGrokPreToolUse(regPayload, env)
	if err != nil {
		t.Fatalf("EvaluateGrokPreToolUse register: %v", err)
	}
	if dec.Kind != DecisionAllowWithUpdatedInput {
		t.Fatalf("register decision = %s (%s), want allow_with_updated_input", dec.Kind, dec.Reason)
	}
	if dec.UpdatedInput["session_id"] != "grok-dev" || dec.UpdatedInput["session_secret"] != "sec_grok_123" {
		t.Fatalf("unexpected register UpdatedInput: %#v", dec.UpdatedInput)
	}
	if dec.UpdatedInput["vendor"] != "grok" || dec.UpdatedInput["conversation_id"] != nativeSID {
		t.Fatalf("missing vendor/conversation_id in UpdatedInput: %#v", dec.UpdatedInput)
	}
	meta, _ := dec.UpdatedInput["metadata"].(map[string]any)
	if meta["tmux_pane"] != "%42" || meta["transcript_path"] != filepath.Join(sessionDir, "updates.jsonl") {
		t.Fatalf("unexpected register metadata: %#v", meta)
	}

	// Verify Claude-compatible PreToolUse stdout envelope via ToHookJSON(HarnessGrok).
	out := dec.ToHookJSON(harness.HarnessGrok)
	hso, _ := out["hookSpecificOutput"].(map[string]any)
	if hso["hookEventName"] != "PreToolUse" || hso["permissionDecision"] != "allow" || hso["updatedInput"] == nil {
		t.Fatalf("unexpected ToHookJSON envelope: %#v", out)
	}

	// 2. snake_case payload on mcp__agentelegraph__send injects from_session + session_secret.
	sendPayload := `{
		"session_id": "grok-native-123",
		"cwd": "/workspace/demo",
		"tool_name": "mcp__agentelegraph__send",
		"tool_input": {"to_session": "peer-a", "body": "hi"}
	}`
	sendDec, err := EvaluateGrokPreToolUse(sendPayload, env)
	if err != nil {
		t.Fatalf("EvaluateGrokPreToolUse send: %v", err)
	}
	if sendDec.Kind != DecisionAllowWithUpdatedInput {
		t.Fatalf("send decision = %s, want allow_with_updated_input", sendDec.Kind)
	}
	if sendDec.UpdatedInput["from_session"] != "grok-dev" || sendDec.UpdatedInput["session_secret"] != "sec_grok_123" {
		t.Fatalf("unexpected send UpdatedInput: %#v", sendDec.UpdatedInput)
	}

	// 3. Cross-session secret leak protection: targeting a different from_session must NOT inject session_secret.
	otherSend := `{
		"sessionId": "grok-native-123",
		"cwd": "/workspace/demo",
		"toolName": "agentelegraph__send",
		"toolInput": {"from_session": "someone-else", "to_session": "peer-a", "body": "hi"}
	}`
	otherDec, err := EvaluateGrokPreToolUse(otherSend, env)
	if err != nil {
		t.Fatalf("EvaluateGrokPreToolUse other send: %v", err)
	}
	if otherDec.Kind != DecisionAllow {
		t.Fatalf("expected plain Allow with no secret leak, got %s %#v", otherDec.Kind, otherDec.UpdatedInput)
	}

	// 4. Title mismatch on register denies with rename hint.
	mismatchPayload := `{
		"sessionId": "grok-native-123",
		"cwd": "/workspace/demo",
		"toolName": "agentelegraph__register",
		"toolInput": {"session_id": "wrong-name"}
	}`
	denyDec, err := EvaluateGrokPreToolUse(mismatchPayload, env)
	if err != nil {
		t.Fatalf("EvaluateGrokPreToolUse mismatch: %v", err)
	}
	if denyDec.Kind != DecisionDeny || !strings.Contains(denyDec.Reason, "/rename") {
		t.Fatalf("expected deny with /rename hint, got %s %q", denyDec.Kind, denyDec.Reason)
	}
}

func TestEvaluateGrokPostToolUseCachesCredentials(t *testing.T) {
	stateDir := t.TempDir()
	env := GrokHookEnv{
		StateDir:     stateDir,
		EnvSessionID: "grok-env-sid",
	}

	payload := `{
		"toolName": "agentelegraph__register",
		"cwd": "/workspace/demo",
		"toolInput": {"session_id": "grok-agent", "mode": "on-demand"},
		"toolResult": {
			"session": {"session_id": "grok-agent", "workspace": "/workspace/demo"},
			"session_secret": "sec_fresh_999",
			"mode": "on-demand"
		}
	}`
	outcome := EvaluateGrokPostToolUse(payload, env)
	if outcome == nil || outcome.RegisteredSessionID != "grok-agent" {
		t.Fatalf("unexpected PostToolUse outcome: %+v", outcome)
	}

	rec, ok := client.LoadCredentialInDir(stateDir, "grok-env-sid")
	if !ok || rec.SessionSecret == nil || *rec.SessionSecret != "sec_fresh_999" {
		t.Fatalf("expected cached secret sec_fresh_999, got %+v ok=%v", rec, ok)
	}
	if rec.SessionID == nil || *rec.SessionID != "grok-agent" {
		t.Fatalf("unexpected cached SessionID: %+v", rec)
	}
}

func TestHandleGrokSessionStartPreRegistersAndDegradesOffline(t *testing.T) {
	grokHome := t.TempDir()
	stateDir := t.TempDir()
	cwd := "/workspace/demo"
	nativeSID := "grok-start-1"
	writeGrokSummaryFixture(
		t,
		filepath.Join(grokHome, "sessions", EncodeGrokSessionCwd(cwd)),
		nativeSID,
		`{"generated_title":"grok-starter","title_is_manual":true}`,
		true,
	)

	var gotBody map[string]any
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/sessions/register" {
			http.NotFound(w, r)
			return
		}
		_ = json.NewDecoder(r.Body).Decode(&gotBody)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"session":{"session_id":"grok-starter","vendor":"grok","workspace":"/workspace/demo"},"session_secret":"sec_http_1","mode":"on-demand","unread_count":0,"active_peers":[]}`))
	}))
	defer srv.Close()

	env := GrokHookEnv{
		LaunchMode:    "on-demand",
		StateDir:      stateDir,
		BrokerBaseURL: srv.URL,
		GrokHome:      grokHome,
	}
	raw := `{"sessionId":"grok-start-1","cwd":"/workspace/demo"}`
	outcome := HandleGrokSessionStart(context.Background(), raw, env)
	if !outcome.PreRegistered || outcome.MuxTitle != "grok-starter" {
		t.Fatalf("unexpected SessionStart outcome: %+v", outcome)
	}
	if gotBody["vendor"] != "grok" || gotBody["session_id"] != "grok-starter" {
		t.Fatalf("unexpected register POST body: %#v", gotBody)
	}
	rec, ok := client.LoadCredentialInDir(stateDir, nativeSID)
	if !ok || rec.SessionSecret == nil || *rec.SessionSecret != "sec_http_1" {
		t.Fatalf("expected persisted credential from SessionStart, got %+v ok=%v", rec, ok)
	}

	// Offline broker degrades gracefully without panicking or failing.
	offlineEnv := env
	offlineEnv.BrokerBaseURL = "http://127.0.0.1:1"
	offline := HandleGrokSessionStart(context.Background(), raw, offlineEnv)
	if offline.PreRegistered || offline.MuxTitle != "grok-starter" {
		t.Fatalf("expected graceful offline degradation, got %+v", offline)
	}
}

func TestHandleGrokPromptSubmitPreRegistersAndRespectsTitleMismatch(t *testing.T) {
	grokHome := t.TempDir()
	stateDir := t.TempDir()
	timingDir := t.TempDir()
	cwd := "/workspace/demo"
	nativeSID := "grok-prompt-1"
	writeGrokSummaryFixture(
		t,
		filepath.Join(grokHome, "sessions", EncodeGrokSessionCwd(cwd)),
		nativeSID,
		`{"generated_title":"grok-renamed","title_is_manual":true}`,
		true,
	)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"session":{"session_id":"grok-renamed","vendor":"grok","workspace":"/workspace/demo"},"session_secret":"sec_prompt_1","mode":"on-demand","unread_count":0,"active_peers":[]}`))
	}))
	defer srv.Close()

	env := GrokHookEnv{
		LaunchMode:    "on-demand",
		StateDir:      stateDir,
		BrokerBaseURL: srv.URL,
		GrokHome:      grokHome,
	}

	// Matching prompt pre-registers and records timing.
	okRaw := `{"sessionId":"grok-prompt-1","cwd":"/workspace/demo","prompt":"/agentelegraph register as \"grok-renamed\""}`
	outcome := HandleGrokPromptSubmit(context.Background(), okRaw, timingDir, env, 12345)
	if !outcome.PreRegistered || !outcome.TimingRecorded || outcome.MuxTitle != "grok-renamed" {
		t.Fatalf("unexpected PromptSubmit outcome: %+v", outcome)
	}

	// Mismatched prompt session name short-circuits without pre-registering.
	mismatchRaw := `{"sessionId":"grok-prompt-1","cwd":"/workspace/demo","prompt":"/agentelegraph register as \"other-name\""}`
	mismatch := HandleGrokPromptSubmit(context.Background(), mismatchRaw, timingDir, env, 12346)
	if mismatch.PreRegistered || mismatch.MuxTitle != "" {
		t.Fatalf("expected mismatch short-circuit, got %+v", mismatch)
	}
}
