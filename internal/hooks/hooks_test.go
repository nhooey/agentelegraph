package hooks

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/client"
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
	postOut := EvaluateClaudePostRegister(string(postPayload), env, nil)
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
	waitOut := EvaluateClaudePostWaitForMessage(string(waitPayload), display.DefaultDisplayFormat())
	if waitOut == nil || !strings.Contains(waitOut["systemMessage"].(string), "Checks passed") {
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
	if _, err := RecordConversationTitle(stateDir, "conv-2", "agy-worker", 1_000); err != nil {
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
