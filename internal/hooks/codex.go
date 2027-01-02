package hooks

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// CodexHookEnv holds environment inputs for Codex CLI lifecycle hooks.
type CodexHookEnv struct {
	LaunchMode    string
	LaunchName    string
	StateDir      string
	BrokerBaseURL string
	MuxMetadata   map[string]string
}

// CodexHookEnvFromEnv reads Codex hook runtime environment from process env and config.
func CodexHookEnvFromEnv() CodexHookEnv {
	return CodexHookEnv(HookRuntimeEnvFromEnv(harness.HarnessCodex))
}

func (e CodexHookEnv) toRuntimeEnv() HookRuntimeEnv {
	return HookRuntimeEnv(e)
}

// ExtractCodexSessionTitle extracts the latest session title from a Codex rollout JSONL string.
func ExtractCodexSessionTitle(jsonl string) string {
	return ExtractCodexSessionTitleFromBytes([]byte(jsonl), true)
}

// ExtractCodexSessionTitleFromBytes scans lines in reverse for the latest title or thread_name record.
func ExtractCodexSessionTitleFromBytes(data []byte, startedAtBOF bool) string {
	slice := data
	if !startedAtBOF {
		firstNL := bytes.IndexByte(slice, '\n')
		if firstNL < 0 {
			return ""
		}
		slice = slice[firstNL+1:]
	}
	lines := bytes.Split(slice, []byte("\n"))
	for i := len(lines) - 1; i >= 0; i-- {
		line := bytes.TrimSpace(lines[i])
		if len(line) == 0 {
			continue
		}
		var entry map[string]any
		if json.Unmarshal(line, &entry) != nil {
			continue
		}
		for _, key := range []string{"title", "thread_name"} {
			if s, ok := entry[key].(string); ok {
				if trimmed := strings.TrimSpace(s); trimmed != "" {
					return trimmed
				}
			}
		}
		if payload, ok := entry["payload"].(map[string]any); ok {
			for _, key := range []string{"title", "thread_name"} {
				if s, ok := payload[key].(string); ok {
					if trimmed := strings.TrimSpace(s); trimmed != "" {
						return trimmed
					}
				}
			}
		}
	}
	return ""
}

// ReadCodexRolloutTitle reads the latest title from a Codex rollout JSONL file with bounded tail/head reads.
func ReadCodexRolloutTitle(path string) (string, error) {
	return readBoundedJSONLTitle(path, ExtractCodexSessionTitleFromBytes)
}

// CheckCodexRolloutFile verifies that requestedSessionID matches the latest title in rolloutPath.
func CheckCodexRolloutFile(rolloutPath, requestedSessionID string) HookDecision {
	nativeTitle, err := ReadCodexRolloutTitle(rolloutPath)
	if err != nil {
		return DenyDecision(fmt.Sprintf("failed to read Codex rollout file %q: %v", rolloutPath, err))
	}
	adapter, _ := harness.Lookup(harness.HarnessCodex)
	return ValidateSessionNameParity(requestedSessionID, nativeTitle, adapter.RenameHint)
}

func buildCodexSessionStartContext(sessionID, mode, workspace string) map[string]any {
	if sessionID == "" && mode == "" && workspace == "" {
		return nil
	}
	ctxObj := map[string]any{
		"vendor": "codex",
	}
	if sessionID != "" {
		ctxObj["session_id"] = sessionID
	}
	if mode != "" {
		ctxObj["mode"] = mode
	}
	if workspace != "" {
		ctxObj["workspace"] = workspace
	}
	return buildAdditionalContextHookOutput("SessionStart", ctxObj)
}

// CodexSessionStartOutcome holds the outcome of handling a Codex SessionStart hook.
type CodexSessionStartOutcome struct {
	MuxTitle      string
	PreRegistered bool
	HookOutput    map[string]any
}

type codexSessionStartPayload struct {
	SessionID      string `json:"session_id"`
	TranscriptPath string `json:"transcript_path"`
	Cwd            string `json:"cwd"`
}

// HandleCodexSessionStart handles a Codex SessionStart JSON payload.
func HandleCodexSessionStart(ctx context.Context, rawJSON string, env CodexHookEnv) CodexSessionStartOutcome {
	var payload codexSessionStartPayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return CodexSessionStartOutcome{}
	}
	var rolloutTitle string
	if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
		if t, err := ReadCodexRolloutTitle(tp); err == nil {
			rolloutTitle = t
		}
	}
	rt := env.toRuntimeEnv()
	sessionID := firstNonEmptyString(rolloutTitle, rt.NormalizedLaunchName())
	mode, _ := rt.ParsedLaunchMode()
	workspace, _ := client.NonEmptyTrimmed(payload.Cwd)

	if sessionID != "" && workspace != "" {
		if reg := PreRegisterHookSession(ctx, harness.HarnessCodex, rt, PreRegisterHookRequest{
			NativeSessionID: payload.SessionID,
			TranscriptPath:  payload.TranscriptPath,
			SessionID:       sessionID,
			Workspace:       workspace,
			Mode:            mode,
		}); reg != nil {
			return CodexSessionStartOutcome{
				MuxTitle:      reg.Session.SessionID.String(),
				PreRegistered: true,
				HookOutput:    buildPreRegisteredContextHookOutput("codex", "SessionStart", reg, workspace),
			}
		}
	}

	return CodexSessionStartOutcome{
		MuxTitle:      sessionID,
		PreRegistered: false,
		HookOutput:    buildCodexSessionStartContext(sessionID, rt.NormalizedLaunchMode(), workspace),
	}
}

// EvaluateCodexSessionStart evaluates Codex SessionStart locally without contacting the broker.
func EvaluateCodexSessionStart(rawJSON string, env CodexHookEnv) map[string]any {
	var payload codexSessionStartPayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return nil
	}
	var rolloutTitle string
	if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
		if t, err := ReadCodexRolloutTitle(tp); err == nil {
			rolloutTitle = t
		}
	}
	rt := env.toRuntimeEnv()
	sessionID := firstNonEmptyString(rolloutTitle, rt.NormalizedLaunchName())
	workspace, _ := client.NonEmptyTrimmed(payload.Cwd)
	return buildCodexSessionStartContext(sessionID, rt.NormalizedLaunchMode(), workspace)
}

// CodexPromptSubmitOutcome holds the outcome of handling Codex UserPromptSubmit.
type CodexPromptSubmitOutcome struct {
	TimingRecorded bool
	MuxTitle       string
	PreRegistered  bool
	HookOutput     map[string]any
}

type codexPromptSubmitPayload struct {
	SessionID      string `json:"session_id"`
	TranscriptPath string `json:"transcript_path"`
	Cwd            string `json:"cwd"`
	Prompt         string `json:"prompt"`
}

// HandleCodexPromptSubmit handles a Codex UserPromptSubmit JSON payload.
func HandleCodexPromptSubmit(
	ctx context.Context,
	rawJSON string,
	timingDir string,
	env CodexHookEnv,
	nowMs int64,
) CodexPromptSubmitOutcome {
	var payload codexPromptSubmitPayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return CodexPromptSubmitOutcome{}
	}
	matched, ok := ParseRegisterPrompt(payload.Prompt)
	if !ok {
		return CodexPromptSubmitOutcome{}
	}
	workspace, ok := client.NonEmptyTrimmed(payload.Cwd)
	if !ok {
		return CodexPromptSubmitOutcome{}
	}
	timingRecorded := RecordPromptSubmitTiming(timingDir, payload.Prompt, workspace, payload.SessionID, nowMs, false)

	var rolloutTitle string
	if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
		if t, err := ReadCodexRolloutTitle(tp); err == nil {
			rolloutTitle = t
		}
	}
	if matched.SessionID != "" && rolloutTitle != "" && matched.SessionID != rolloutTitle {
		return CodexPromptSubmitOutcome{TimingRecorded: timingRecorded}
	}

	rt := env.toRuntimeEnv()
	sessionID := firstNonEmptyString(matched.SessionID, rolloutTitle, rt.NormalizedLaunchName())

	var cachedMode *core.RegisterMode
	if cached, found := rt.LoadCredential(payload.SessionID); found {
		if rawMode, ok := client.NonEmptyTrimmedPtr(cached.Mode); ok {
			if m, err := core.ParseRegisterMode(rawMode); err == nil {
				cachedMode = &m
			}
		}
	}
	mode := matched.Mode
	if mode == nil {
		mode = cachedMode
	}
	if mode == nil {
		mode, _ = rt.ParsedLaunchMode()
	}

	if sessionID != "" {
		if reg := PreRegisterHookSession(ctx, harness.HarnessCodex, rt, PreRegisterHookRequest{
			NativeSessionID: payload.SessionID,
			TranscriptPath:  payload.TranscriptPath,
			SessionID:       sessionID,
			Workspace:       workspace,
			Mode:            mode,
		}); reg != nil {
			return CodexPromptSubmitOutcome{
				TimingRecorded: timingRecorded,
				MuxTitle:       reg.Session.SessionID.String(),
				PreRegistered:  true,
				HookOutput:     buildPreRegisteredContextHookOutput("codex", "UserPromptSubmit", reg, workspace),
			}
		}
	}

	return CodexPromptSubmitOutcome{
		TimingRecorded: timingRecorded,
		MuxTitle:       sessionID,
	}
}

type codexPreToolUsePayload struct {
	SessionID      string         `json:"session_id"`
	ToolName       string         `json:"tool_name"`
	ToolInput      map[string]any `json:"tool_input"`
	TranscriptPath string         `json:"transcript_path"`
	Cwd            string         `json:"cwd"`
}

// EvaluateCodexPreToolUse evaluates a Codex PreToolUse JSON payload across all 6 compact MCP tools.
func EvaluateCodexPreToolUse(rawJSON string, env CodexHookEnv) (HookDecision, error) {
	var payload codexPreToolUsePayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return HookDecision{}, fmt.Errorf("failed to parse Codex hook JSON payload: %w", err)
	}
	rt := env.toRuntimeEnv()
	return EvaluateStandardPreToolUse(
		harness.HarnessCodex,
		rt,
		StandardPreToolUseInput{
			NativeSessionID: payload.SessionID,
			ToolName:        payload.ToolName,
			ToolInput:       payload.ToolInput,
			Workspace:       payload.Cwd,
			TranscriptPath:  payload.TranscriptPath,
		},
		func() (string, error) {
			if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
				title, err := ReadCodexRolloutTitle(tp)
				if err != nil {
					if errors.Is(err, os.ErrNotExist) {
						return rt.NormalizedLaunchName(), nil
					}
					return "", fmt.Errorf("failed to read Codex rollout file %q: %w", tp, err)
				}
				if title != "" {
					return title, nil
				}
			}
			return rt.NormalizedLaunchName(), nil
		},
	), nil
}

type codexPostToolUsePayload struct {
	SessionID      string         `json:"session_id"`
	ToolName       string         `json:"tool_name"`
	ToolInput      map[string]any `json:"tool_input"`
	ToolResponse   any            `json:"tool_response"`
	TranscriptPath string         `json:"transcript_path"`
	Cwd            string         `json:"cwd"`
}

// CodexPostToolUseOutcome holds the outcome of handling a Codex PostToolUse register/wait payload.
type CodexPostToolUseOutcome struct {
	RegisteredSessionID string
}

// EvaluateCodexPostToolUse evaluates a Codex PostToolUse payload and caches 0o600 credentials.
func EvaluateCodexPostToolUse(rawJSON string, env CodexHookEnv) *CodexPostToolUseOutcome {
	var payload codexPostToolUsePayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return nil
	}
	rt := env.toRuntimeEnv()
	outcome := EvaluateStandardPostRegister(
		harness.HarnessCodex,
		rt,
		StandardPostRegisterInput{
			NativeSessionID: payload.SessionID,
			ToolName:        payload.ToolName,
			ToolInput:       payload.ToolInput,
			ToolResponse:    payload.ToolResponse,
			Workspace:       payload.Cwd,
		},
		nil,
		func() string {
			if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
				if t, err := ReadCodexRolloutTitle(tp); err == nil {
					return t
				}
			}
			return ""
		},
	)
	if outcome == nil {
		return nil
	}
	return &CodexPostToolUseOutcome{
		RegisteredSessionID: outcome.RegisteredSessionID,
	}
}
