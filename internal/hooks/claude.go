package hooks

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"strings"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// ClaudeHookEnv holds environment inputs for Claude Code hooks.
type ClaudeHookEnv struct {
	LaunchMode    string
	LaunchName    string
	SecretsDir    string
	BrokerBaseURL string
	MuxMetadata   map[string]string
}

// ClaudeHookEnvFromEnv reads Claude hook runtime environment from process env & config.
func ClaudeHookEnvFromEnv() ClaudeHookEnv {
	rt := HookRuntimeEnvFromEnv(harness.HarnessClaudeCode)
	return ClaudeHookEnv{
		LaunchMode:    rt.LaunchMode,
		LaunchName:    rt.LaunchName,
		SecretsDir:    rt.StateDir,
		BrokerBaseURL: rt.BrokerBaseURL,
		MuxMetadata:   rt.MuxMetadata,
	}
}

func (e ClaudeHookEnv) toRuntimeEnv() HookRuntimeEnv {
	return HookRuntimeEnv{
		LaunchMode:    e.LaunchMode,
		LaunchName:    e.LaunchName,
		StateDir:      e.SecretsDir,
		BrokerBaseURL: e.BrokerBaseURL,
		MuxMetadata:   e.MuxMetadata,
	}
}

// ClaudeSessionStartOutcome holds the outcome of handling a Claude SessionStart hook.
type ClaudeSessionStartOutcome struct {
	MuxTitle      string
	PreRegistered bool
	HookOutput    map[string]any
}

type claudeSessionStartPayload struct {
	SessionID      string `json:"session_id"`
	TranscriptPath string `json:"transcript_path"`
	Cwd            string `json:"cwd"`
}

func buildClaudePreRegisteredHookOutput(hookEventName string, reg *broker.RegisterResponse, workspace string) map[string]any {
	return buildPreRegisteredContextHookOutput("claude-code", hookEventName, reg, workspace)
}

// HandleClaudeSessionStart handles a Claude Code SessionStart JSON payload.
func HandleClaudeSessionStart(ctx context.Context, rawJSON string, env ClaudeHookEnv) ClaudeSessionStartOutcome {
	var payload claudeSessionStartPayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return ClaudeSessionStartOutcome{}
	}
	var transcriptTitle string
	if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
		if t, err := ReadClaudeTranscriptTitle(tp); err == nil {
			transcriptTitle = t
		}
	}
	rt := env.toRuntimeEnv()
	sessionID := transcriptTitle
	if sessionID == "" {
		sessionID = rt.NormalizedLaunchName()
	}
	mode, _ := rt.ParsedLaunchMode()
	workspace, _ := client.NonEmptyTrimmed(payload.Cwd)

	if sessionID != "" && workspace != "" {
		if reg := PreRegisterHookSession(ctx, harness.HarnessClaudeCode, rt, PreRegisterHookRequest{
			NativeSessionID: payload.SessionID,
			TranscriptPath:  payload.TranscriptPath,
			SessionID:       sessionID,
			Workspace:       workspace,
			Mode:            mode,
		}); reg != nil {
			return ClaudeSessionStartOutcome{
				MuxTitle:      reg.Session.SessionID.String(),
				PreRegistered: true,
				HookOutput:    buildClaudePreRegisteredHookOutput("SessionStart", reg, workspace),
			}
		}
	}

	return ClaudeSessionStartOutcome{
		MuxTitle:      sessionID,
		PreRegistered: false,
		HookOutput:    EvaluateClaudeSessionStart(rawJSON, env),
	}
}

// EvaluateClaudeSessionStart evaluates Claude SessionStart locally without contacting the broker.
func EvaluateClaudeSessionStart(rawJSON string, env ClaudeHookEnv) map[string]any {
	var payload claudeSessionStartPayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return nil
	}
	var transcriptTitle string
	if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
		if t, err := ReadClaudeTranscriptTitle(tp); err == nil {
			transcriptTitle = t
		}
	}
	rt := env.toRuntimeEnv()
	sessionID := transcriptTitle
	if sessionID == "" {
		sessionID = rt.NormalizedLaunchName()
	}
	mode := rt.NormalizedLaunchMode()
	workspace, _ := client.NonEmptyTrimmed(payload.Cwd)
	if sessionID == "" && mode == "" && workspace == "" {
		return nil
	}
	ctxObj := map[string]any{
		"vendor": "claude-code",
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

// ClaudePromptSubmitOutcome holds the outcome of handling Claude UserPromptSubmit.
type ClaudePromptSubmitOutcome struct {
	TimingRecorded bool
	MuxTitle       string
	PreRegistered  bool
	HookOutput     map[string]any
}

type claudePromptSubmitPayload struct {
	SessionID      string `json:"session_id"`
	TranscriptPath string `json:"transcript_path"`
	Cwd            string `json:"cwd"`
	Prompt         string `json:"prompt"`
}

// HandleClaudePromptSubmit handles a Claude Code UserPromptSubmit JSON payload.
func HandleClaudePromptSubmit(
	ctx context.Context,
	rawJSON string,
	timingDir string,
	env ClaudeHookEnv,
	nowMs int64,
) ClaudePromptSubmitOutcome {
	var payload claudePromptSubmitPayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return ClaudePromptSubmitOutcome{}
	}
	matched, ok := ParseRegisterPrompt(payload.Prompt)
	if !ok {
		return ClaudePromptSubmitOutcome{}
	}
	workspace, ok := client.NonEmptyTrimmed(payload.Cwd)
	if !ok {
		return ClaudePromptSubmitOutcome{}
	}
	timingRecorded := RecordPromptSubmitTiming(timingDir, payload.Prompt, workspace, payload.SessionID, nowMs, false)

	var transcriptTitle string
	if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
		if t, err := ReadClaudeTranscriptTitle(tp); err == nil {
			transcriptTitle = t
		}
	}
	if matched.SessionID != "" && transcriptTitle != "" && matched.SessionID != transcriptTitle {
		return ClaudePromptSubmitOutcome{TimingRecorded: timingRecorded}
	}

	rt := env.toRuntimeEnv()
	sessionID := matched.SessionID
	if sessionID == "" {
		sessionID = transcriptTitle
	}
	if sessionID == "" {
		sessionID = rt.NormalizedLaunchName()
	}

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
		if reg := PreRegisterHookSession(ctx, harness.HarnessClaudeCode, rt, PreRegisterHookRequest{
			NativeSessionID: payload.SessionID,
			TranscriptPath:  payload.TranscriptPath,
			SessionID:       sessionID,
			Workspace:       workspace,
			Mode:            mode,
		}); reg != nil {
			return ClaudePromptSubmitOutcome{
				TimingRecorded: timingRecorded,
				MuxTitle:       reg.Session.SessionID.String(),
				PreRegistered:  true,
				HookOutput:     buildClaudePreRegisteredHookOutput("UserPromptSubmit", reg, workspace),
			}
		}
	}

	return ClaudePromptSubmitOutcome{
		TimingRecorded: timingRecorded,
		MuxTitle:       sessionID,
	}
}

type claudePreToolUsePayload struct {
	SessionID      string         `json:"session_id"`
	ToolName       string         `json:"tool_name"`
	ToolInput      map[string]any `json:"tool_input"`
	TranscriptPath string         `json:"transcript_path"`
	Cwd            string         `json:"cwd"`
}

// EvaluateClaudePreRegister evaluates a Claude Code PreToolUse JSON payload across all 6 MCP tools.
func EvaluateClaudePreRegister(rawJSON string, env ClaudeHookEnv) (HookDecision, error) {
	var payload claudePreToolUsePayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return HookDecision{}, fmt.Errorf("failed to parse hook JSON payload: %w", err)
	}
	rt := env.toRuntimeEnv()
	return EvaluateStandardPreToolUse(
		harness.HarnessClaudeCode,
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
				title, err := ReadClaudeTranscriptTitle(tp)
				if err != nil {
					return "", fmt.Errorf("failed to read Claude transcript file %q: %w", tp, err)
				}
				return title, nil
			}
			return "", nil
		},
	), nil
}

type claudePostToolUsePayload struct {
	SessionID      string         `json:"session_id"`
	ToolName       string         `json:"tool_name"`
	ToolInput      map[string]any `json:"tool_input"`
	ToolResponse   any            `json:"tool_response"`
	TranscriptPath string         `json:"transcript_path"`
}

// ClaudePostToolMode selects which Claude Code PostToolUse behavior EvaluateClaudePostToolUse runs.
type ClaudePostToolMode string

const (
	// ClaudePostToolRegister caches credentials and emits register/unread reminders.
	ClaudePostToolRegister ClaudePostToolMode = "register"
	// ClaudePostToolDisplay formats tool result cards into PostToolUse systemMessage.
	ClaudePostToolDisplay ClaudePostToolMode = "display"
)

// ClaudePostToolUseOutcome holds the outcome of handling a Claude Code PostToolUse payload.
type ClaudePostToolUseOutcome struct {
	RegisteredSessionID string
	HookOutput          map[string]any
}

type claudePostDisplayRule struct {
	formatToolName     string
	matchEnvelope      func(map[string]any) bool
	requireEchoFalse   bool
	respectRenderNever bool
}

var claudePostDisplayRules = map[MCPToolKind]claudePostDisplayRule{
	MCPToolWait: {
		formatToolName: "wait",
		matchEnvelope: func(m map[string]any) bool {
			_, ok := m["messages"]
			return ok
		},
	},
	MCPToolSend: {
		matchEnvelope: func(m map[string]any) bool {
			_, a := m["message"]
			_, b := m["deliveries"]
			_, c := m["matched_sessions"]
			return a || b || c
		},
		requireEchoFalse: true,
	},
	MCPToolRevoke: {
		matchEnvelope: func(m map[string]any) bool {
			_, ok := m["message"]
			return ok
		},
		requireEchoFalse: true,
	},
	MCPToolAck: {
		matchEnvelope: func(m map[string]any) bool {
			_, ok := m["message"]
			return ok
		},
		respectRenderNever: true,
	},
	MCPToolQuery: {
		matchEnvelope: func(m map[string]any) bool {
			_, hasView := m["view"]
			_, hasItems := m["items"]
			return hasView && hasItems
		},
		respectRenderNever: true,
	},
}

// EvaluateClaudePostToolUse handles both Claude Code PostToolUse hooks (`claude-post-register`
// and `claude-post-wait-for-message`) through one shared payload parser and dispatcher.
func EvaluateClaudePostToolUse(
	rawJSON string,
	mode ClaudePostToolMode,
	env ClaudeHookEnv,
	fmtCfg *display.DisplayFormat,
) *ClaudePostToolUseOutcome {
	var payload claudePostToolUsePayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return nil
	}
	if mode == ClaudePostToolRegister {
		rt := env.toRuntimeEnv()
		outcome := EvaluateStandardPostRegister(
			harness.HarnessClaudeCode,
			rt,
			StandardPostRegisterInput{
				NativeSessionID: payload.SessionID,
				ToolName:        payload.ToolName,
				ToolInput:       payload.ToolInput,
				ToolResponse:    payload.ToolResponse,
			},
			fmtCfg,
			func() string {
				if tp, ok := client.NonEmptyTrimmed(payload.TranscriptPath); ok {
					if t, err := ReadClaudeTranscriptTitle(tp); err == nil {
						return t
					}
				}
				return ""
			},
		)
		if outcome == nil {
			return nil
		}
		return &ClaudePostToolUseOutcome{
			RegisteredSessionID: outcome.RegisteredSessionID,
			HookOutput:          outcome.IntoSystemMessageJSON(),
		}
	}

	style := display.DefaultDisplayFormat()
	if fmtCfg != nil {
		style = *fmtCfg
	}
	toolKind := MCPToolWait
	if payload.ToolName != "" {
		parsed, ok := ParseMCPToolKind(payload.ToolName)
		if !ok {
			return nil
		}
		toolKind = parsed
	}
	rule, ok := claudePostDisplayRules[toolKind]
	if !ok {
		return nil
	}
	envelope := UnwrapToolResponseJSONMatching(payload.ToolResponse, rule.matchEnvelope)
	if envelope == nil {
		return nil
	}
	echoVal, hasEcho := envelope["echo_rendered"].(bool)
	switch {
	case rule.requireEchoFalse:
		if !hasEcho || echoVal {
			return nil
		}
	case rule.respectRenderNever:
		if style.ProgrammaticRender == display.ProgrammaticRenderNever || (hasEcho && echoVal) {
			return nil
		}
	default:
		if hasEcho && echoVal {
			return nil
		}
	}
	formatName := rule.formatToolName
	if formatName == "" {
		formatName = payload.ToolName
	}
	formatted := display.FormatToolResultCard(formatName, envelope, style, display.PlainTarget(), NowUnixMs())
	if formatted == nil || *formatted == "" {
		return nil
	}
	return &ClaudePostToolUseOutcome{
		HookOutput: map[string]any{"systemMessage": *formatted},
	}
}

// ReadClaudeTranscriptTitle reads the most recent custom-title entry from a Claude Code JSONL transcript
// using bounded tail reads with a bounded head fallback for large transcripts.
func ReadClaudeTranscriptTitle(path string) (string, error) {
	return readBoundedJSONLTitle(path, ExtractLatestCustomTitleFromBytes)
}

// ExtractLatestCustomTitle extracts the most recent custom-title entry from a Claude JSONL string.
func ExtractLatestCustomTitle(jsonl string) string {
	return ExtractLatestCustomTitleFromBytes([]byte(jsonl), true)
}

// ExtractLatestCustomTitleFromBytes scans lines in reverse for the latest custom-title record.
func ExtractLatestCustomTitleFromBytes(data []byte, startedAtBOF bool) string {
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
		if t, _ := entry["type"].(string); t != "custom-title" {
			continue
		}
		for _, key := range []string{"customTitle", "custom_title"} {
			if raw, ok := entry[key].(string); ok {
				if trimmed := strings.TrimSpace(raw); trimmed != "" {
					return trimmed
				}
			}
		}
	}
	return ""
}
