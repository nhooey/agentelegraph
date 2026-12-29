package hooks

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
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
	peers := make([]map[string]any, 0, len(reg.ActivePeers))
	for _, peer := range reg.ActivePeers {
		peers = append(peers, map[string]any{
			"session_id": peer.SessionID.String(),
			"vendor":     peer.Vendor.String(),
			"mode":       string(peer.Mode),
		})
	}
	ctxObj := map[string]any{
		"vendor":         "claude-code",
		"session_id":     reg.Session.SessionID.String(),
		"mode":           string(reg.Mode),
		"workspace":      workspace,
		"pre_registered": true,
		"unread_count":   reg.UnreadCount,
		"active_peers":   peers,
	}
	summary, err := json.Marshal(ctxObj)
	if err != nil {
		return nil
	}
	return map[string]any{
		"hookSpecificOutput": map[string]any{
			"hookEventName":     hookEventName,
			"additionalContext": "agentelegraph session context: " + string(summary),
		},
	}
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
	summary, err := json.Marshal(ctxObj)
	if err != nil {
		return nil
	}
	return map[string]any{
		"hookSpecificOutput": map[string]any{
			"hookEventName":     "SessionStart",
			"additionalContext": "agentelegraph session context: " + string(summary),
		},
	}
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

// ClaudePostRegisterOutcome holds the outcome of handling Claude PostToolUse register/wait.
type ClaudePostRegisterOutcome struct {
	RegisteredSessionID string
	HookOutput          map[string]any
}

// EvaluateClaudePostRegister evaluates a Claude Code PostToolUse payload for register or wait.
func EvaluateClaudePostRegister(rawJSON string, env ClaudeHookEnv, fmtCfg *display.DisplayFormat) *ClaudePostRegisterOutcome {
	var payload claudePostToolUsePayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return nil
	}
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
	return &ClaudePostRegisterOutcome{
		RegisteredSessionID: outcome.RegisteredSessionID,
		HookOutput:          outcome.IntoSystemMessageJSON(),
	}
}

// EvaluateClaudePostWaitForMessage evaluates a Claude Code PostToolUse payload for wait, send, revoke, query, or ack.
func EvaluateClaudePostWaitForMessage(rawJSON string, fmtCfg display.DisplayFormat) map[string]any {
	var payload claudePostToolUsePayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return nil
	}
	tool := payload.ToolName
	if tool == "" || IsWaitToolName(tool) {
		envelope := UnwrapToolResponseJSONMatching(payload.ToolResponse, func(m map[string]any) bool {
			_, ok := m["messages"]
			return ok
		})
		if envelope == nil {
			return nil
		}
		if echo, ok := envelope["echo_rendered"].(bool); ok && echo {
			return nil
		}
		formatted := display.FormatToolResultCard("wait", envelope, fmtCfg, display.PlainTarget(), NowUnixMs())
		if formatted == nil || *formatted == "" {
			return nil
		}
		return map[string]any{"systemMessage": *formatted}
	}

	isSend := MatchesMCPToolName(tool, "send")
	isRevoke := MatchesMCPToolName(tool, "revoke")
	isQuery := MatchesMCPToolName(tool, "query")
	isAck := MatchesMCPToolName(tool, "ack")
	if !isSend && !isRevoke && !isQuery && !isAck {
		return nil
	}

	envelope := UnwrapToolResponseJSONMatching(payload.ToolResponse, func(m map[string]any) bool {
		if isSend {
			_, a := m["message"]
			_, b := m["deliveries"]
			_, c := m["matched_sessions"]
			return a || b || c
		}
		if isRevoke || isAck {
			_, ok := m["message"]
			return ok
		}
		_, hasView := m["view"]
		_, hasItems := m["items"]
		return hasView && hasItems
	})
	if envelope == nil {
		return nil
	}

	echoVal, hasEcho := envelope["echo_rendered"].(bool)
	if isSend || isRevoke {
		if !hasEcho || echoVal {
			return nil
		}
	} else if fmtCfg.ProgrammaticRender == display.ProgrammaticRenderNever || (hasEcho && echoVal) {
		return nil
	}

	formatted := display.FormatToolResultCard(tool, envelope, fmtCfg, display.PlainTarget(), NowUnixMs())
	if formatted == nil || *formatted == "" {
		return nil
	}
	return map[string]any{"systemMessage": *formatted}
}

var transcriptTailWindows = []int64{65_536, 262_144, 1_048_576}

const transcriptHeadFallbackWindow int64 = 65_536

// ReadClaudeTranscriptTitle reads the most recent custom-title entry from a Claude Code JSONL transcript
// using bounded tail reads with a bounded head fallback for large transcripts.
func ReadClaudeTranscriptTitle(path string) (string, error) {
	f, err := os.Open(path)
	if err != nil {
		return "", err
	}
	defer func() { _ = f.Close() }()

	info, err := f.Stat()
	if err != nil {
		return "", err
	}
	fileLen := info.Size()
	if fileLen == 0 {
		return "", nil
	}

	for _, window := range transcriptTailWindows {
		offset := max(fileLen-window, 0)
		if _, err := f.Seek(offset, io.SeekStart); err != nil {
			return "", err
		}
		buf := make([]byte, min(window, fileLen-offset))
		n, err := io.ReadFull(f, buf)
		if err != nil && !errors.Is(err, io.ErrUnexpectedEOF) && !errors.Is(err, io.EOF) {
			return "", err
		}
		if title := ExtractLatestCustomTitleFromBytes(buf[:n], offset == 0); title != "" {
			return title, nil
		}
		if offset == 0 {
			return "", nil
		}
	}

	if _, err := f.Seek(0, io.SeekStart); err != nil {
		return "", err
	}
	headBuf := make([]byte, min(transcriptHeadFallbackWindow, fileLen))
	n, err := io.ReadFull(f, headBuf)
	if err != nil && !errors.Is(err, io.ErrUnexpectedEOF) && !errors.Is(err, io.EOF) {
		return "", err
	}
	head := headBuf[:n]
	if lastNL := bytes.LastIndexByte(head, '\n'); lastNL >= 0 {
		head = head[:lastNL]
	}
	return ExtractLatestCustomTitleFromBytes(head, true), nil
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
