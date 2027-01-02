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

func TestCodexHooksSessionStartPromptSubmitPreAndPostToolUse(t *testing.T) {
	dir := t.TempDir()
	rollout := filepath.Join(dir, "rollout.jsonl")
	if err := os.WriteFile(rollout, []byte("{\"type\":\"session_meta\",\"payload\":{\"title\":\"codex-worker\"}}\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	stateDir := filepath.Join(dir, "codex")

	var gotBody map[string]any
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/sessions/register" {
			http.NotFound(w, r)
			return
		}
		_ = json.NewDecoder(r.Body).Decode(&gotBody)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"session":{"session_id":"codex-worker","vendor":"codex","workspace":"/work/repo"},"session_secret":"sec-codex-1","mode":"on-demand","unread_count":0,"active_peers":[]}`))
	}))
	defer srv.Close()

	env := CodexHookEnv{
		LaunchMode:    "on-demand",
		LaunchName:    "codex-worker",
		StateDir:      stateDir,
		BrokerBaseURL: srv.URL,
		MuxMetadata:   map[string]string{"tmux_pane": "%9"},
	}

	// 1. SessionStart pre-registers and emits hookSpecificOutput.additionalContext.
	ssPayload, _ := json.Marshal(map[string]any{
		"session_id":      "codex-sess-1",
		"transcript_path": rollout,
		"cwd":             "/work/repo",
	})
	ssOut := HandleCodexSessionStart(context.Background(), string(ssPayload), env)
	if !ssOut.PreRegistered || ssOut.MuxTitle != "codex-worker" || ssOut.HookOutput == nil {
		t.Fatalf("unexpected Codex SessionStart outcome: %+v", ssOut)
	}
	hso := ssOut.HookOutput["hookSpecificOutput"].(map[string]any)
	if hso["hookEventName"] != "SessionStart" || !strings.Contains(hso["additionalContext"].(string), `"vendor":"codex"`) {
		t.Fatalf("unexpected Codex SessionStart envelope: %#v", ssOut.HookOutput)
	}
	if gotBody["vendor"] != "codex" || gotBody["session_id"] != "codex-worker" {
		t.Fatalf("unexpected Codex pre-register body: %#v", gotBody)
	}

	// 2. PostToolUse caches rotated session_secret with 0o600 permissions.
	postPayload, _ := json.Marshal(map[string]any{
		"session_id":      "codex-sess-1",
		"transcript_path": rollout,
		"cwd":             "/work/repo",
		"tool_name":       "mcp__agentelegraph__register",
		"tool_input":      map[string]any{"session_id": "codex-worker", "mode": "on-demand"},
		"tool_response": map[string]any{
			"session":        map[string]any{"session_id": "codex-worker", "workspace": "/work/repo"},
			"session_secret": "sec-codex-rotated",
			"mode":           "on-demand",
		},
	})
	postOut := EvaluateCodexPostToolUse(string(postPayload), env)
	if postOut == nil || postOut.RegisteredSessionID != "codex-worker" {
		t.Fatalf("unexpected Codex PostToolUse outcome: %+v", postOut)
	}
	rec, ok := client.LoadCredentialInDir(stateDir, "codex-sess-1")
	if !ok || rec.SessionSecret == nil || *rec.SessionSecret != "sec-codex-rotated" {
		t.Fatalf("expected cached rotated secret, got %+v ok=%v", rec, ok)
	}

	// 3. PreToolUse injects cached credentials and emits codex_hook_specific envelope.
	prePayload, _ := json.Marshal(map[string]any{
		"session_id":      "codex-sess-1",
		"transcript_path": rollout,
		"cwd":             "/work/repo",
		"tool_name":       "mcp__agentelegraph__send",
		"tool_input":      map[string]any{"to_session": "peer-a", "body": "ping"},
	})
	dec, err := EvaluateCodexPreToolUse(string(prePayload), env)
	if err != nil {
		t.Fatalf("EvaluateCodexPreToolUse: %v", err)
	}
	if dec.Kind != DecisionAllowWithUpdatedInput || dec.UpdatedInput["from_session"] != "codex-worker" || dec.UpdatedInput["session_secret"] != "sec-codex-rotated" {
		t.Fatalf("unexpected Codex PreToolUse decision: %+v", dec)
	}
	codexEnv := dec.ToHookJSON(harness.HarnessCodex)
	preHSO := codexEnv["hookSpecificOutput"].(map[string]any)
	if preHSO["hookEventName"] != "PreToolUse" || preHSO["permissionDecision"] != "allow" {
		t.Fatalf("unexpected Codex PreToolUse envelope: %#v", codexEnv)
	}

	// 4. Plain Allow emits {"continue": true} per harnesses/codex/lifecycle.yaml verdict_map.
	allowEnv := AllowDecision().ToHookJSON(harness.HarnessCodex)
	if allowEnv == nil || allowEnv["continue"] != true {
		t.Fatalf("expected {\"continue\": true} for Codex plain allow, got %#v", allowEnv)
	}

	// 5. Title mismatch denies with codex_hook_specific deny envelope.
	mismatchPayload, _ := json.Marshal(map[string]any{
		"session_id":      "codex-sess-1",
		"transcript_path": rollout,
		"cwd":             "/work/repo",
		"tool_name":       "mcp__agentelegraph__register",
		"tool_input":      map[string]any{"session_id": "wrong-name"},
	})
	denyDec, err := EvaluateCodexPreToolUse(string(mismatchPayload), env)
	if err != nil || denyDec.Kind != DecisionDeny {
		t.Fatalf("expected Deny on mismatch, got %+v err=%v", denyDec, err)
	}
	denyEnv := denyDec.ToHookJSON(harness.HarnessCodex)
	denyHSO := denyEnv["hookSpecificOutput"].(map[string]any)
	if denyHSO["permissionDecision"] != "deny" || denyHSO["permissionDecisionReason"] == "" {
		t.Fatalf("unexpected Codex deny envelope: %#v", denyEnv)
	}

	// 6. UserPromptSubmit records timing and pre-registers with UserPromptSubmit additionalContext.
	timingDir := filepath.Join(dir, "timing")
	psPayload, _ := json.Marshal(map[string]any{
		"session_id":      "codex-sess-1",
		"transcript_path": rollout,
		"cwd":             "/work/repo",
		"prompt":          `/agentelegraph register as "codex-worker"`,
	})
	psOut := HandleCodexPromptSubmit(context.Background(), string(psPayload), timingDir, env, 20_000)
	if !psOut.TimingRecorded || !psOut.PreRegistered || psOut.HookOutput == nil {
		t.Fatalf("unexpected Codex PromptSubmit outcome: %+v", psOut)
	}
	psHSO := psOut.HookOutput["hookSpecificOutput"].(map[string]any)
	if psHSO["hookEventName"] != "UserPromptSubmit" {
		t.Fatalf("unexpected Codex PromptSubmit hookEventName: %#v", psHSO)
	}
}

func TestCodexPreToolUseLaunchNameFallbacksAndRenamedRolloutPrecedence(t *testing.T) {
	dir := t.TempDir()
	env := CodexHookEnv{
		LaunchMode: "on-demand",
		LaunchName: "codex-fallback",
		StateDir:   filepath.Join(dir, "codex"),
	}

	t.Run("missing rollout falls back to LaunchName", func(t *testing.T) {
		missing := filepath.Join(dir, "does-not-exist.jsonl")
		payload, _ := json.Marshal(map[string]any{
			"session_id":      "codex-missing-1",
			"transcript_path": missing,
			"cwd":             "/work/repo",
			"tool_name":       "mcp__agentelegraph__register",
			"tool_input":      map[string]any{},
		})
		dec, err := EvaluateCodexPreToolUse(string(payload), env)
		if err != nil {
			t.Fatalf("EvaluateCodexPreToolUse: %v", err)
		}
		if dec.Kind != DecisionAllowWithUpdatedInput || dec.UpdatedInput["session_id"] != "codex-fallback" {
			t.Fatalf("expected LaunchName fallback injection, got %+v", dec)
		}

		mismatchPayload, _ := json.Marshal(map[string]any{
			"session_id":      "codex-missing-1",
			"transcript_path": missing,
			"cwd":             "/work/repo",
			"tool_name":       "mcp__agentelegraph__register",
			"tool_input":      map[string]any{"session_id": "wrong-name"},
		})
		denyDec, err := EvaluateCodexPreToolUse(string(mismatchPayload), env)
		if err != nil || denyDec.Kind != DecisionDeny {
			t.Fatalf("expected Deny on mismatch against LaunchName fallback, got %+v err=%v", denyDec, err)
		}
	})

	t.Run("untitled rollout falls back to LaunchName", func(t *testing.T) {
		untitled := filepath.Join(dir, "untitled.jsonl")
		if err := os.WriteFile(untitled, []byte("{\"type\":\"event_msg\",\"payload\":{\"text\":\"hello\"}}\n"), 0o600); err != nil {
			t.Fatal(err)
		}
		payload, _ := json.Marshal(map[string]any{
			"session_id":      "codex-untitled-1",
			"transcript_path": untitled,
			"cwd":             "/work/repo",
			"tool_name":       "mcp__agentelegraph__register",
			"tool_input":      map[string]any{},
		})
		dec, err := EvaluateCodexPreToolUse(string(payload), env)
		if err != nil {
			t.Fatalf("EvaluateCodexPreToolUse: %v", err)
		}
		if dec.Kind != DecisionAllowWithUpdatedInput || dec.UpdatedInput["session_id"] != "codex-fallback" {
			t.Fatalf("expected LaunchName fallback on untitled rollout, got %+v", dec)
		}
	})

	t.Run("renamed rollout takes precedence over LaunchName", func(t *testing.T) {
		renamed := filepath.Join(dir, "renamed.jsonl")
		content := strings.Join([]string{
			`{"type":"session_meta","payload":{"title":"codex-initial"}}`,
			`{"type":"thread_name","thread_name":"codex-renamed"}`,
		}, "\n") + "\n"
		if err := os.WriteFile(renamed, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
		payload, _ := json.Marshal(map[string]any{
			"session_id":      "codex-renamed-1",
			"transcript_path": renamed,
			"cwd":             "/work/repo",
			"tool_name":       "mcp__agentelegraph__register",
			"tool_input":      map[string]any{},
		})
		dec, err := EvaluateCodexPreToolUse(string(payload), env)
		if err != nil {
			t.Fatalf("EvaluateCodexPreToolUse: %v", err)
		}
		if dec.Kind != DecisionAllowWithUpdatedInput || dec.UpdatedInput["session_id"] != "codex-renamed" {
			t.Fatalf("expected renamed rollout title precedence, got %+v", dec)
		}

		stalePayload, _ := json.Marshal(map[string]any{
			"session_id":      "codex-renamed-1",
			"transcript_path": renamed,
			"cwd":             "/work/repo",
			"tool_name":       "mcp__agentelegraph__register",
			"tool_input":      map[string]any{"session_id": "codex-fallback"},
		})
		denyDec, err := EvaluateCodexPreToolUse(string(stalePayload), env)
		if err != nil || denyDec.Kind != DecisionDeny {
			t.Fatalf("expected Deny when requested session_id matches stale LaunchName instead of renamed rollout, got %+v err=%v", denyDec, err)
		}

		if chk := CheckCodexRolloutFile(renamed, "codex-renamed"); chk.Kind != DecisionAllow {
			t.Fatalf("expected CheckCodexRolloutFile Allow for codex-renamed, got %+v", chk)
		}
	})
}

func TestCodexPostToolUseCrossSessionWaitDoesNotOverwriteLocalCredentials(t *testing.T) {
	dir := t.TempDir()
	stateDir := filepath.Join(dir, "codex")
	env := CodexHookEnv{
		LaunchMode: "on-demand",
		LaunchName: "codex-local",
		StateDir:   stateDir,
	}

	// Seed local cached credentials for codex-sess-1.
	regPayload, _ := json.Marshal(map[string]any{
		"session_id": "codex-sess-1",
		"cwd":        "/work/repo",
		"tool_name":  "mcp__agentelegraph__register",
		"tool_input": map[string]any{"session_id": "codex-local", "mode": "on-demand"},
		"tool_response": map[string]any{
			"session":        map[string]any{"session_id": "codex-local", "workspace": "/work/repo"},
			"session_secret": "sec-local",
			"mode":           "on-demand",
		},
	})
	if out := EvaluateCodexPostToolUse(string(regPayload), env); out == nil || out.RegisteredSessionID != "codex-local" {
		t.Fatalf("unexpected initial register PostToolUse outcome: %+v", out)
	}

	// Cross-session wait response carries another session's ID and secret; must NOT clobber local cache.
	crossWaitPayload, _ := json.Marshal(map[string]any{
		"session_id": "codex-sess-1",
		"cwd":        "/work/repo",
		"tool_name":  "mcp__agentelegraph__wait",
		"tool_input": map[string]any{"session_id": "peer-remote"},
		"tool_response": map[string]any{
			"session":        map[string]any{"session_id": "peer-remote", "workspace": "/work/repo"},
			"session_secret": "sec-remote",
			"mode":           "listen",
		},
	})
	_ = EvaluateCodexPostToolUse(string(crossWaitPayload), env)

	rec, ok := client.LoadCredentialInDir(stateDir, "codex-sess-1")
	if !ok {
		t.Fatal("expected cached local credential to remain present")
	}
	if rec.SessionID == nil || *rec.SessionID != "codex-local" {
		got := "<nil>"
		if rec.SessionID != nil {
			got = *rec.SessionID
		}
		t.Errorf("cached SessionID clobbered: got %q, want %q", got, "codex-local")
	}
	if rec.SessionSecret == nil || *rec.SessionSecret != "sec-local" {
		got := "<nil>"
		if rec.SessionSecret != nil {
			got = *rec.SessionSecret
		}
		t.Errorf("cached SessionSecret clobbered: got %q, want %q", got, "sec-local")
	}

	// Same-session wait rotation DOES update the cached secret.
	sameWaitPayload, _ := json.Marshal(map[string]any{
		"session_id": "codex-sess-1",
		"cwd":        "/work/repo",
		"tool_name":  "mcp__agentelegraph__wait",
		"tool_input": map[string]any{"session_id": "codex-local"},
		"tool_response": map[string]any{
			"session":        map[string]any{"session_id": "codex-local", "workspace": "/work/repo"},
			"session_secret": "sec-local-rotated",
			"mode":           "listen",
		},
	})
	_ = EvaluateCodexPostToolUse(string(sameWaitPayload), env)

	rec, ok = client.LoadCredentialInDir(stateDir, "codex-sess-1")
	if !ok || rec.SessionID == nil || *rec.SessionID != "codex-local" || rec.SessionSecret == nil || *rec.SessionSecret != "sec-local-rotated" {
		t.Fatalf("expected same-session wait to rotate cached secret, got %+v ok=%v", rec, ok)
	}
}
