package hooks

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"os"
	"path/filepath"
	"strings"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// GrokHookEnv holds environment inputs for Grok Build CLI lifecycle hooks.
type GrokHookEnv struct {
	LaunchMode    string
	LaunchName    string
	StateDir      string
	BrokerBaseURL string
	MuxMetadata   map[string]string
	GrokHome      string
	EnvSessionID  string
}

// DefaultGrokHome resolves $GROK_HOME, falling back to ~/.grok.
func DefaultGrokHome() string {
	if raw := client.ReadNonEmptyEnv(harness.EnvGrokHome); raw != "" {
		return raw
	}
	home, err := os.UserHomeDir()
	if err != nil || strings.TrimSpace(home) == "" {
		return ""
	}
	return filepath.Join(home, ".grok")
}

// GrokHookEnvFromEnv reads Grok hook runtime environment from process env and config.
func GrokHookEnvFromEnv() GrokHookEnv {
	rt := HookRuntimeEnvFromEnv(harness.HarnessGrok)
	return GrokHookEnv{
		LaunchMode:    rt.LaunchMode,
		LaunchName:    rt.LaunchName,
		StateDir:      rt.StateDir,
		BrokerBaseURL: rt.BrokerBaseURL,
		MuxMetadata:   rt.MuxMetadata,
		GrokHome:      DefaultGrokHome(),
		EnvSessionID:  client.ReadNonEmptyEnv(harness.EnvGrokSessionID),
	}
}

func (e GrokHookEnv) toRuntimeEnv() HookRuntimeEnv {
	return HookRuntimeEnv{
		LaunchMode:    e.LaunchMode,
		LaunchName:    e.LaunchName,
		StateDir:      e.StateDir,
		BrokerBaseURL: e.BrokerBaseURL,
		MuxMetadata:   e.MuxMetadata,
	}
}

// GrokSessionFiles holds resolved title and transcript paths from a Grok session directory.
type GrokSessionFiles struct {
	SummaryPath    string
	TranscriptPath string
	ManualTitle    string
}

type grokSummaryJSON struct {
	GeneratedTitle string `json:"generated_title"`
	Title          string `json:"title"`
	TitleIsManual  bool   `json:"title_is_manual"`
	Info           struct {
		Cwd string `json:"cwd"`
	} `json:"info"`
}

// EncodeGrokSessionCwd URL-encodes cwd for O(1) lookup under $GROK_HOME/sessions/<encoded-cwd>/.
func EncodeGrokSessionCwd(cwd string) string {
	return url.PathEscape(cwd)
}

func isSafeSessionIDComponent(sessionID string) bool {
	if sessionID == "" || sessionID == "." || sessionID == ".." {
		return false
	}
	return !strings.ContainsAny(sessionID, `/\`) && !strings.Contains(sessionID, "..")
}

func readGrokSummary(summaryPath string) (grokSummaryJSON, error) {
	raw, err := os.ReadFile(summaryPath)
	if err != nil {
		return grokSummaryJSON{}, err
	}
	var parsed grokSummaryJSON
	if err := json.Unmarshal(raw, &parsed); err != nil {
		return grokSummaryJSON{}, fmt.Errorf("parse Grok summary %q: %w", summaryPath, err)
	}
	return parsed, nil
}

func grokManualTitleFromSummary(summary grokSummaryJSON) string {
	if !summary.TitleIsManual {
		return ""
	}
	return firstNonEmptyString(summary.GeneratedTitle, summary.Title)
}

func resolveGrokTranscriptPath(sessionDir string) string {
	candidate := filepath.Join(sessionDir, "updates.jsonl")
	if info, err := os.Stat(candidate); err == nil && !info.IsDir() {
		return candidate
	}
	return ""
}

// ResolveGrokSessionFiles resolves summary.json and updates.jsonl for a Grok session.
// Uses O(1) URL-encoded <cwd> lookup first and falls back to a bounded scan across
// $GROK_HOME/sessions/*/<session-id>/summary.json for >255-byte hashed directory names.
func ResolveGrokSessionFiles(grokHome, cwd, sessionID string) (GrokSessionFiles, error) {
	cleanHome, okHome := client.NonEmptyTrimmed(grokHome)
	cleanSID, okSID := client.NonEmptyTrimmed(sessionID)
	if !okHome || !okSID || !isSafeSessionIDComponent(cleanSID) {
		return GrokSessionFiles{}, nil
	}
	sessionsRoot := filepath.Join(cleanHome, "sessions")
	cleanCwd, hasCwd := client.NonEmptyTrimmed(cwd)

	// 1. O(1) direct path via URL-encoded cwd (Grok switches to slug+hash above 255 bytes).
	if hasCwd {
		if encoded := EncodeGrokSessionCwd(cleanCwd); len(encoded) <= 255 && isSafeSessionIDComponent(encoded) {
			sessionDir := filepath.Join(sessionsRoot, encoded, cleanSID)
			summaryPath := filepath.Join(sessionDir, "summary.json")
			summary, err := readGrokSummary(summaryPath)
			if err == nil {
				return GrokSessionFiles{
					SummaryPath:    summaryPath,
					TranscriptPath: resolveGrokTranscriptPath(sessionDir),
					ManualTitle:    grokManualTitleFromSummary(summary),
				}, nil
			}
			if !errors.Is(err, os.ErrNotExist) {
				return GrokSessionFiles{}, err
			}
		}
	}

	// 2. Bounded fallback scan across $GROK_HOME/sessions/*/<session-id>/summary.json.
	entries, err := os.ReadDir(sessionsRoot)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return GrokSessionFiles{}, nil
		}
		return GrokSessionFiles{}, err
	}

	var fallback *GrokSessionFiles
	for _, entry := range entries {
		if !entry.IsDir() {
			continue
		}
		groupDir := filepath.Join(sessionsRoot, entry.Name())
		sessionDir := filepath.Join(groupDir, cleanSID)
		summaryPath := filepath.Join(sessionDir, "summary.json")
		summary, readErr := readGrokSummary(summaryPath)
		if readErr != nil {
			if errors.Is(readErr, os.ErrNotExist) {
				continue
			}
			return GrokSessionFiles{}, readErr
		}
		candidate := GrokSessionFiles{
			SummaryPath:    summaryPath,
			TranscriptPath: resolveGrokTranscriptPath(sessionDir),
			ManualTitle:    grokManualTitleFromSummary(summary),
		}
		if hasCwd && grokGroupMatchesCwd(groupDir, summary, cleanCwd) {
			return candidate, nil
		}
		if fallback == nil {
			c := candidate
			fallback = &c
		}
	}
	if fallback != nil {
		return *fallback, nil
	}
	return GrokSessionFiles{}, nil
}

func grokGroupMatchesCwd(groupDir string, summary grokSummaryJSON, cwd string) bool {
	if sCwd, ok := client.NonEmptyTrimmed(summary.Info.Cwd); ok && sCwd == cwd {
		return true
	}
	raw, err := os.ReadFile(filepath.Join(groupDir, ".cwd"))
	if err != nil {
		return false
	}
	return strings.TrimSpace(string(raw)) == cwd
}

type grokHookPayloadRaw struct {
	SessionIDCamel  string         `json:"sessionId"`
	SessionIDSnake  string         `json:"session_id"`
	ToolNameCamel   string         `json:"toolName"`
	ToolNameSnake   string         `json:"tool_name"`
	ToolInputCamel  map[string]any `json:"toolInput"`
	ToolInputSnake  map[string]any `json:"tool_input"`
	ToolResultCamel any            `json:"toolResult"`
	ToolRespSnake   any            `json:"tool_response"`
	TranscriptCamel string         `json:"transcriptPath"`
	TranscriptSnake string         `json:"transcript_path"`
	Cwd             string         `json:"cwd"`
	WorkspaceRoot   string         `json:"workspaceRoot"`
	Prompt          string         `json:"prompt"`
}

type grokHookPayload struct {
	SessionID      string
	ToolName       string
	ToolInput      map[string]any
	ToolResponse   any
	TranscriptPath string
	Workspace      string
	Prompt         string
}

func firstNonEmptyString(values ...string) string {
	for _, raw := range values {
		if trimmed, ok := client.NonEmptyTrimmed(raw); ok {
			return trimmed
		}
	}
	return ""
}

func parseGrokHookPayload(rawJSON, fallbackSessionID string) (grokHookPayload, error) {
	var raw grokHookPayloadRaw
	if err := json.Unmarshal([]byte(rawJSON), &raw); err != nil {
		return grokHookPayload{}, fmt.Errorf("failed to parse Grok hook JSON payload: %w", err)
	}
	toolInput := raw.ToolInputCamel
	if toolInput == nil {
		toolInput = raw.ToolInputSnake
	}
	toolResp := raw.ToolResultCamel
	if toolResp == nil {
		toolResp = raw.ToolRespSnake
	}
	return grokHookPayload{
		SessionID:      firstNonEmptyString(raw.SessionIDCamel, raw.SessionIDSnake, fallbackSessionID),
		ToolName:       firstNonEmptyString(raw.ToolNameCamel, raw.ToolNameSnake),
		ToolInput:      toolInput,
		ToolResponse:   toolResp,
		TranscriptPath: firstNonEmptyString(raw.TranscriptCamel, raw.TranscriptSnake),
		Workspace:      firstNonEmptyString(raw.Cwd, raw.WorkspaceRoot),
		Prompt:         raw.Prompt,
	}, nil
}

// GrokSessionStartOutcome holds the outcome of handling a Grok SessionStart hook.
type GrokSessionStartOutcome struct {
	MuxTitle      string
	PreRegistered bool
}

// HandleGrokSessionStart handles a Grok Build CLI SessionStart JSON payload.
func HandleGrokSessionStart(ctx context.Context, rawJSON string, env GrokHookEnv) GrokSessionStartOutcome {
	payload, err := parseGrokHookPayload(rawJSON, env.EnvSessionID)
	if err != nil {
		return GrokSessionStartOutcome{}
	}
	files, _ := ResolveGrokSessionFiles(env.GrokHome, payload.Workspace, payload.SessionID)
	transcriptPath := firstNonEmptyString(payload.TranscriptPath, files.TranscriptPath)

	rt := env.toRuntimeEnv()
	sessionID := firstNonEmptyString(files.ManualTitle, rt.NormalizedLaunchName())
	mode, _ := rt.ParsedLaunchMode()

	if sessionID != "" && payload.Workspace != "" {
		if reg := PreRegisterHookSession(ctx, harness.HarnessGrok, rt, PreRegisterHookRequest{
			NativeSessionID: payload.SessionID,
			TranscriptPath:  transcriptPath,
			SessionID:       sessionID,
			Workspace:       payload.Workspace,
			Mode:            mode,
		}); reg != nil {
			return GrokSessionStartOutcome{
				MuxTitle:      reg.Session.SessionID.String(),
				PreRegistered: true,
			}
		}
	}

	return GrokSessionStartOutcome{
		MuxTitle:      sessionID,
		PreRegistered: false,
	}
}

// GrokPromptSubmitOutcome holds the outcome of handling a Grok UserPromptSubmit hook.
type GrokPromptSubmitOutcome struct {
	TimingRecorded bool
	MuxTitle       string
	PreRegistered  bool
}

// HandleGrokPromptSubmit handles a Grok Build CLI UserPromptSubmit JSON payload.
func HandleGrokPromptSubmit(
	ctx context.Context,
	rawJSON string,
	timingDir string,
	env GrokHookEnv,
	nowMs int64,
) GrokPromptSubmitOutcome {
	payload, err := parseGrokHookPayload(rawJSON, env.EnvSessionID)
	if err != nil {
		return GrokPromptSubmitOutcome{}
	}
	matched, ok := ParseRegisterPrompt(payload.Prompt)
	if !ok || payload.Workspace == "" {
		return GrokPromptSubmitOutcome{}
	}
	timingRecorded := RecordPromptSubmitTiming(timingDir, payload.Prompt, payload.Workspace, payload.SessionID, nowMs, false)

	files, _ := ResolveGrokSessionFiles(env.GrokHome, payload.Workspace, payload.SessionID)
	transcriptPath := firstNonEmptyString(payload.TranscriptPath, files.TranscriptPath)
	if matched.SessionID != "" && files.ManualTitle != "" && matched.SessionID != files.ManualTitle {
		return GrokPromptSubmitOutcome{TimingRecorded: timingRecorded}
	}

	rt := env.toRuntimeEnv()
	sessionID := firstNonEmptyString(matched.SessionID, files.ManualTitle, rt.NormalizedLaunchName())

	var cachedMode *core.RegisterMode
	if cached, found := rt.LoadCredential(payload.SessionID); found {
		if rawMode, ok := client.NonEmptyTrimmedPtr(cached.Mode); ok {
			if m, parseErr := core.ParseRegisterMode(rawMode); parseErr == nil {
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
		if reg := PreRegisterHookSession(ctx, harness.HarnessGrok, rt, PreRegisterHookRequest{
			NativeSessionID: payload.SessionID,
			TranscriptPath:  transcriptPath,
			SessionID:       sessionID,
			Workspace:       payload.Workspace,
			Mode:            mode,
		}); reg != nil {
			return GrokPromptSubmitOutcome{
				TimingRecorded: timingRecorded,
				MuxTitle:       reg.Session.SessionID.String(),
				PreRegistered:  true,
			}
		}
	}

	return GrokPromptSubmitOutcome{
		TimingRecorded: timingRecorded,
		MuxTitle:       sessionID,
	}
}

// EvaluateGrokPreToolUse evaluates a Grok PreToolUse JSON payload across all 6 compact MCP tools.
func EvaluateGrokPreToolUse(rawJSON string, env GrokHookEnv) (HookDecision, error) {
	payload, err := parseGrokHookPayload(rawJSON, env.EnvSessionID)
	if err != nil {
		return HookDecision{}, err
	}
	files, filesErr := ResolveGrokSessionFiles(env.GrokHome, payload.Workspace, payload.SessionID)
	transcriptPath := firstNonEmptyString(payload.TranscriptPath, files.TranscriptPath)

	rt := env.toRuntimeEnv()
	return EvaluateStandardPreToolUse(
		harness.HarnessGrok,
		rt,
		StandardPreToolUseInput{
			NativeSessionID: payload.SessionID,
			ToolName:        payload.ToolName,
			ToolInput:       payload.ToolInput,
			Workspace:       payload.Workspace,
			TranscriptPath:  transcriptPath,
		},
		func() (string, error) {
			if filesErr != nil {
				return "", filesErr
			}
			return files.ManualTitle, nil
		},
	), nil
}

// GrokPostToolUseOutcome holds the outcome of handling a Grok PostToolUse register/wait payload.
type GrokPostToolUseOutcome struct {
	RegisteredSessionID string
}

// EvaluateGrokPostToolUse evaluates a Grok PostToolUse payload and caches 0o600 credentials.
func EvaluateGrokPostToolUse(rawJSON string, env GrokHookEnv) *GrokPostToolUseOutcome {
	payload, err := parseGrokHookPayload(rawJSON, env.EnvSessionID)
	if err != nil {
		return nil
	}
	rt := env.toRuntimeEnv()
	outcome := EvaluateStandardPostRegister(
		harness.HarnessGrok,
		rt,
		StandardPostRegisterInput{
			NativeSessionID: payload.SessionID,
			ToolName:        payload.ToolName,
			ToolInput:       payload.ToolInput,
			ToolResponse:    payload.ToolResponse,
			Workspace:       payload.Workspace,
		},
		nil,
		func() string {
			files, resolveErr := ResolveGrokSessionFiles(env.GrokHome, payload.Workspace, payload.SessionID)
			if resolveErr != nil {
				return ""
			}
			return files.ManualTitle
		},
	)
	if outcome == nil {
		return nil
	}
	return &GrokPostToolUseOutcome{
		RegisteredSessionID: outcome.RegisteredSessionID,
	}
}
