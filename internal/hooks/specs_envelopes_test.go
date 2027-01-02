package hooks

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"

	"github.com/santhosh-tekuri/jsonschema/v6"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

func compileHookEnvelopeSchema(t *testing.T, schemaFile string) *jsonschema.Schema {
	t.Helper()
	path := filepath.Join("testdata", "schemas", schemaFile)
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatalf("read schema %s: %v", path, err)
	}
	doc, err := jsonschema.UnmarshalJSON(bytes.NewReader(raw))
	if err != nil {
		t.Fatalf("parse schema %s: %v", path, err)
	}
	compiler := jsonschema.NewCompiler()
	url := "https://agentelegraph.local/hook-schemas/" + schemaFile
	if err := compiler.AddResource(url, doc); err != nil {
		t.Fatalf("add schema resource %s: %v", schemaFile, err)
	}
	compiled, err := compiler.Compile(url)
	if err != nil {
		t.Fatalf("compile schema %s: %v", schemaFile, err)
	}
	return compiled
}

func assertEnvelopeMatchesSchema(t *testing.T, schemaFile string, payload map[string]any) {
	t.Helper()
	if payload == nil {
		t.Fatalf("expected non-nil JSON payload for schema %s", schemaFile)
	}
	encoded, err := json.Marshal(payload)
	if err != nil {
		t.Fatalf("marshal payload for %s: %v", schemaFile, err)
	}
	inst, err := jsonschema.UnmarshalJSON(bytes.NewReader(encoded))
	if err != nil {
		t.Fatalf("re-parse payload for %s: %v", schemaFile, err)
	}
	schema := compileHookEnvelopeSchema(t, schemaFile)
	if err := schema.Validate(inst); err != nil {
		t.Fatalf("hook payload %s failed strict schema %s: %v", string(encoded), schemaFile, err)
	}
}

func assertEnvelopeFailsSchema(t *testing.T, schemaFile string, payload map[string]any) {
	t.Helper()
	encoded, err := json.Marshal(payload)
	if err != nil {
		t.Fatalf("marshal malformed payload for %s: %v", schemaFile, err)
	}
	inst, err := jsonschema.UnmarshalJSON(bytes.NewReader(encoded))
	if err != nil {
		t.Fatalf("re-parse malformed payload for %s: %v", schemaFile, err)
	}
	schema := compileHookEnvelopeSchema(t, schemaFile)
	if err := schema.Validate(inst); err == nil {
		t.Fatalf("malformed hook payload %s unexpectedly passed strict schema %s", string(encoded), schemaFile)
	}
}

func newPreRegisterEnvelopeServer(t *testing.T, vendor, sessionID, mode string) *httptest.Server {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/sessions/register" {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		resp := map[string]any{
			"session": map[string]any{
				"session_id": sessionID,
				"vendor":     vendor,
				"workspace":  "/work/repo",
			},
			"session_secret": "sec-" + vendor + "-1",
			"mode":           mode,
			"unread_count":   0,
			"active_peers":   []any{},
		}
		_ = json.NewEncoder(w).Encode(resp)
	}))
	t.Cleanup(srv.Close)
	return srv
}

func TestEmittedHookEnvelopesValidateStrictlyAgainstHarnessSpecsSchemas(t *testing.T) {
	updated := AllowWithUpdatedInputDecision(map[string]any{"session_id": "peer-a", "session_secret": "sec-1"})
	deny := DenyDecision("session title mismatch")

	t.Run("antigravity_protojson", func(t *testing.T) {
		assertEnvelopeMatchesSchema(t, "antigravity-pre-tool-use.schema.json", AllowDecision().ToHookJSON(harness.HarnessAntigravity))
		assertEnvelopeMatchesSchema(t, "antigravity-pre-tool-use.schema.json", updated.ToHookJSON(harness.HarnessAntigravity))
		assertEnvelopeMatchesSchema(t, "antigravity-pre-tool-use.schema.json", deny.ToHookJSON(harness.HarnessAntigravity))

		tTrue := true
		tFalse := false
		sid, _ := core.ParseSessionId("agy-worker")
		stopElig := AntigravityStopPayload{
			ConversationID:     "conv-1",
			TerminationReason:  "NO_TOOL_CALL",
			FullyIdle:          &tTrue,
			ContinuationActive: &tFalse,
		}
		assertEnvelopeMatchesSchema(t, "antigravity-stop.schema.json", DecideAntigravityStopAction(false, stopElig, nil))
		assertEnvelopeMatchesSchema(t, "antigravity-stop.schema.json", DecideAntigravityStopAction(true, stopElig, &query.SessionQueryRow{
			SessionID: sid,
			Mode:      core.RegisterModeListen,
			Status:    core.RecipientStatusIdle,
		}))

		assertEnvelopeMatchesSchema(t, "antigravity-invocation.schema.json", FormatUserMarkdownInjectSteps("card markdown"))
		assertEnvelopeMatchesSchema(t, "antigravity-invocation.schema.json", FormatPlainDisplayInjectSteps("card markdown"))

		dir := t.TempDir()
		onDemandMode := core.RegisterModeOnDemand
		listenMode := core.RegisterModeListen
		agyOnDemandSrv := newPreRegisterEnvelopeServer(t, "antigravity", "agy-worker", "on-demand")
		agyListenSrv := newPreRegisterEnvelopeServer(t, "antigravity", "agy-worker", "listen")

		ssLocal := HandleAntigravitySessionStart(context.Background(), `{"conversationId":"conv-local","cwd":"/work/repo"}`, AntigravitySessionStartEnv{
			LaunchName: "agy-worker",
			StateDir:   filepath.Join(dir, "agy-state"),
		}, 10_000)
		assertEnvelopeMatchesSchema(t, "antigravity-invocation.schema.json", ssLocal.HookOutput)

		ssPreReg := HandleAntigravitySessionStart(context.Background(), `{"conversationId":"conv-prereg","cwd":"/work/repo"}`, AntigravitySessionStartEnv{
			LaunchName:    "agy-worker",
			LaunchMode:    &listenMode,
			StateDir:      filepath.Join(dir, "agy-state"),
			BrokerBaseURL: agyListenSrv.URL,
			AgyVersion:    "1.6.5",
		}, 10_100)
		assertEnvelopeMatchesSchema(t, "antigravity-invocation.schema.json", ssPreReg.HookOutput)

		psTerm := HandleAntigravityPromptSubmit(context.Background(), `{"conversationId":"conv-term","cwd":"/work/repo","lastUserInput":"/agentelegraph register as \"agy-worker\" on-demand"}`, AntigravityPromptSubmitEnv{
			LaunchMode:     &onDemandMode,
			StateDir:       filepath.Join(dir, "agy-state"),
			TimingDir:      filepath.Join(dir, "agy-timing"),
			BrokerBaseURL:  agyOnDemandSrv.URL,
			AllowTerminate: true,
			AgyVersion:     "1.6.5",
		}, 10_200)
		if !psTerm.Terminated || psTerm.HookOutput["terminationBehavior"] != "terminate" {
			t.Fatalf("expected terminated Antigravity PromptSubmit outcome, got %+v", psTerm)
		}
		assertEnvelopeMatchesSchema(t, "antigravity-invocation.schema.json", psTerm.HookOutput)

		psListen := HandleAntigravityPromptSubmit(context.Background(), `{"conversationId":"conv-listen","cwd":"/work/repo","lastUserInput":"/agentelegraph register as \"agy-worker\" listen"}`, AntigravityPromptSubmitEnv{
			LaunchMode:     &listenMode,
			StateDir:       filepath.Join(dir, "agy-state"),
			TimingDir:      filepath.Join(dir, "agy-timing"),
			BrokerBaseURL:  agyListenSrv.URL,
			AllowTerminate: true,
			AgyVersion:     "1.6.5",
		}, 10_300)
		if psListen.Terminated {
			t.Fatalf("expected listen-mode Antigravity PromptSubmit not to terminate, got %+v", psListen)
		}
		assertEnvelopeMatchesSchema(t, "antigravity-invocation.schema.json", psListen.HookOutput)
	})

	t.Run("claude_hook_specific", func(t *testing.T) {
		if AllowDecision().ToHookJSON(harness.HarnessClaudeCode) != nil {
			t.Fatal("Claude Code plain allow must return nil")
		}
		assertEnvelopeMatchesSchema(t, "claude-pre-tool-use.schema.json", updated.ToHookJSON(harness.HarnessClaudeCode))
		assertEnvelopeMatchesSchema(t, "claude-pre-tool-use.schema.json", deny.ToHookJSON(harness.HarnessClaudeCode))

		dir := t.TempDir()
		claudeSrv := newPreRegisterEnvelopeServer(t, "claude-code", "claude-peer", "listen")

		ssLocal := HandleClaudeSessionStart(context.Background(), `{"session_id":"c-1","cwd":"/work/repo"}`, ClaudeHookEnv{
			LaunchName: "claude-peer",
			LaunchMode: "listen",
		})
		assertEnvelopeMatchesSchema(t, "hook-additional-context.schema.json", ssLocal.HookOutput)

		ssPreReg := HandleClaudeSessionStart(context.Background(), `{"session_id":"c-2","cwd":"/work/repo"}`, ClaudeHookEnv{
			LaunchName:    "claude-peer",
			LaunchMode:    "listen",
			SecretsDir:    filepath.Join(dir, "claude-secrets"),
			BrokerBaseURL: claudeSrv.URL,
		})
		if !ssPreReg.PreRegistered {
			t.Fatalf("expected pre-registered Claude SessionStart, got %+v", ssPreReg)
		}
		assertEnvelopeMatchesSchema(t, "hook-additional-context.schema.json", ssPreReg.HookOutput)

		psOut := HandleClaudePromptSubmit(context.Background(), `{"session_id":"c-3","cwd":"/work/repo","prompt":"/agentelegraph register as \"claude-peer\" listen"}`, filepath.Join(dir, "claude-timing"), ClaudeHookEnv{
			LaunchName:    "claude-peer",
			LaunchMode:    "listen",
			SecretsDir:    filepath.Join(dir, "claude-secrets"),
			BrokerBaseURL: claudeSrv.URL,
		}, 20_000)
		if !psOut.PreRegistered {
			t.Fatalf("expected pre-registered Claude PromptSubmit, got %+v", psOut)
		}
		assertEnvelopeMatchesSchema(t, "hook-additional-context.schema.json", psOut.HookOutput)

		defaultFmt := display.DefaultDisplayFormat()
		waitOutcome := EvaluateClaudePostToolUse(
			`{"tool_name":"mcp__agentelegraph__wait","tool_response":{"timed_out":false,"messages":[{"id":1,"from_session":"peer","body":"hello"}]}}`,
			ClaudePostToolDisplay,
			ClaudeHookEnv{},
			&defaultFmt,
		)
		if waitOutcome == nil {
			t.Fatal("expected non-nil wait outcome")
		}
		assertEnvelopeMatchesSchema(t, "hook-system-message.schema.json", waitOutcome.HookOutput)
	})

	t.Run("codex_hook_specific", func(t *testing.T) {
		assertEnvelopeMatchesSchema(t, "codex-pre-tool-use.schema.json", AllowDecision().ToHookJSON(harness.HarnessCodex))
		assertEnvelopeMatchesSchema(t, "codex-pre-tool-use.schema.json", updated.ToHookJSON(harness.HarnessCodex))
		assertEnvelopeMatchesSchema(t, "codex-pre-tool-use.schema.json", deny.ToHookJSON(harness.HarnessCodex))

		dir := t.TempDir()
		codexSrv := newPreRegisterEnvelopeServer(t, "codex", "codex-peer", "on-demand")

		ssLocal := HandleCodexSessionStart(context.Background(), `{"session_id":"x-1","cwd":"/work/repo"}`, CodexHookEnv{
			LaunchName: "codex-peer",
			LaunchMode: "on-demand",
		})
		assertEnvelopeMatchesSchema(t, "hook-additional-context.schema.json", ssLocal.HookOutput)

		ssPreReg := HandleCodexSessionStart(context.Background(), `{"session_id":"x-2","cwd":"/work/repo"}`, CodexHookEnv{
			LaunchName:    "codex-peer",
			LaunchMode:    "on-demand",
			StateDir:      filepath.Join(dir, "codex-state"),
			BrokerBaseURL: codexSrv.URL,
		})
		if !ssPreReg.PreRegistered {
			t.Fatalf("expected pre-registered Codex SessionStart, got %+v", ssPreReg)
		}
		assertEnvelopeMatchesSchema(t, "hook-additional-context.schema.json", ssPreReg.HookOutput)

		psOut := HandleCodexPromptSubmit(context.Background(), `{"session_id":"x-3","cwd":"/work/repo","prompt":"/agentelegraph register as \"codex-peer\" on-demand"}`, filepath.Join(dir, "codex-timing"), CodexHookEnv{
			LaunchName:    "codex-peer",
			LaunchMode:    "on-demand",
			StateDir:      filepath.Join(dir, "codex-state"),
			BrokerBaseURL: codexSrv.URL,
		}, 20_000)
		if !psOut.PreRegistered {
			t.Fatalf("expected pre-registered Codex PromptSubmit, got %+v", psOut)
		}
		assertEnvelopeMatchesSchema(t, "hook-additional-context.schema.json", psOut.HookOutput)
	})

	t.Run("grok_stdin_json", func(t *testing.T) {
		if AllowDecision().ToHookJSON(harness.HarnessGrok) != nil {
			t.Fatal("Grok plain allow must return nil")
		}
		assertEnvelopeMatchesSchema(t, "claude-pre-tool-use.schema.json", updated.ToHookJSON(harness.HarnessGrok))
		assertEnvelopeMatchesSchema(t, "claude-pre-tool-use.schema.json", deny.ToHookJSON(harness.HarnessGrok))
	})

	t.Run("opencode_in_process", func(t *testing.T) {
		if AllowDecision().ToHookJSON(harness.HarnessOpenCode) != nil || deny.ToHookJSON(harness.HarnessOpenCode) != nil {
			t.Fatal("OpenCode in-process hooks must not emit CLI stdout JSON envelopes")
		}
	})
}

func TestMalformedHookEnvelopesFailStrictSchemaValidation(t *testing.T) {
	cases := []struct {
		name       string
		schemaFile string
		payload    map[string]any
	}{
		{
			name:       "antigravity pre-tool-use invalid decision block",
			schemaFile: "antigravity-pre-tool-use.schema.json",
			payload:    map[string]any{"decision": "block"},
		},
		{
			name:       "antigravity pre-tool-use deny missing reason",
			schemaFile: "antigravity-pre-tool-use.schema.json",
			payload:    map[string]any{"decision": "deny"},
		},
		{
			name:       "antigravity pre-tool-use unexpected extra key",
			schemaFile: "antigravity-pre-tool-use.schema.json",
			payload:    map[string]any{"decision": "allow", "extra": true},
		},
		{
			name:       "antigravity stop invalid decision",
			schemaFile: "antigravity-stop.schema.json",
			payload:    map[string]any{"decision": "block", "reason": "nope"},
		},
		{
			name:       "antigravity stop continue missing reason",
			schemaFile: "antigravity-stop.schema.json",
			payload:    map[string]any{"decision": "continue"},
		},
		{
			name:       "antigravity invocation invalid terminationBehavior",
			schemaFile: "antigravity-invocation.schema.json",
			payload:    map[string]any{"terminationBehavior": "stop"},
		},
		{
			name:       "antigravity invocation unexpected extra key",
			schemaFile: "antigravity-invocation.schema.json",
			payload:    map[string]any{"extra": "bad"},
		},
		{
			name:       "claude pre-tool-use flat decision deny",
			schemaFile: "claude-pre-tool-use.schema.json",
			payload:    map[string]any{"decision": "deny"},
		},
		{
			name:       "claude pre-tool-use allow missing updatedInput",
			schemaFile: "claude-pre-tool-use.schema.json",
			payload: map[string]any{
				"hookSpecificOutput": map[string]any{
					"hookEventName":      "PreToolUse",
					"permissionDecision": "allow",
				},
			},
		},
		{
			name:       "claude pre-tool-use unexpected extra key",
			schemaFile: "claude-pre-tool-use.schema.json",
			payload: map[string]any{
				"extra": true,
				"hookSpecificOutput": map[string]any{
					"hookEventName":            "PreToolUse",
					"permissionDecision":       "deny",
					"permissionDecisionReason": "mismatch",
				},
			},
		},
		{
			name:       "codex pre-tool-use continue false",
			schemaFile: "codex-pre-tool-use.schema.json",
			payload:    map[string]any{"continue": false},
		},
		{
			name:       "codex pre-tool-use continue true with extra key",
			schemaFile: "codex-pre-tool-use.schema.json",
			payload:    map[string]any{"continue": true, "extra": 1},
		},
		{
			name:       "codex pre-tool-use unsupported ask verdict",
			schemaFile: "codex-pre-tool-use.schema.json",
			payload: map[string]any{
				"hookSpecificOutput": map[string]any{
					"hookEventName":            "PreToolUse",
					"permissionDecision":       "ask",
					"permissionDecisionReason": "confirm",
				},
			},
		},
		{
			name:       "additionalContext invalid hookEventName",
			schemaFile: "hook-additional-context.schema.json",
			payload: map[string]any{
				"hookSpecificOutput": map[string]any{
					"hookEventName":     "PreToolUse",
					"additionalContext": "hi",
				},
			},
		},
		{
			name:       "additionalContext empty string",
			schemaFile: "hook-additional-context.schema.json",
			payload: map[string]any{
				"hookSpecificOutput": map[string]any{
					"hookEventName":     "SessionStart",
					"additionalContext": "",
				},
			},
		},
		{
			name:       "systemMessage empty string",
			schemaFile: "hook-system-message.schema.json",
			payload:    map[string]any{"systemMessage": ""},
		},
		{
			name:       "systemMessage unexpected extra key",
			schemaFile: "hook-system-message.schema.json",
			payload:    map[string]any{"systemMessage": "ok", "extra": true},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			assertEnvelopeFailsSchema(t, tc.schemaFile, tc.payload)
		})
	}
}

func TestParseMCPToolKindRecognizesAllFiveHarnessesCanonicalMCPNaming(t *testing.T) {
	serverByHarness := map[harness.Harness]string{
		harness.HarnessAntigravity: "agentelegraph_broker",
		harness.HarnessClaudeCode:  "plugin_agentelegraph_agentelegraph",
		harness.HarnessCodex:       "agentelegraph",
		harness.HarnessGrok:        "agentelegraph",
		harness.HarnessOpenCode:    "agentelegraph",
	}

	for _, adapter := range harness.All() {
		server := serverByHarness[adapter.Harness]
		for _, kind := range allMCPTools {
			canonicalName := adapter.FormatMCPToolName(server, string(kind))
			got, ok := ParseMCPToolKind(canonicalName)
			if !ok || got != kind {
				t.Errorf("harness %s: ParseMCPToolKind(%q) = (%q, %v), want (%q, true)", adapter.Spec.SpecID, canonicalName, got, ok, kind)
			}
		}
	}
}
