package hooks

import (
	"context"
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/workarounds"
)

// --- 1. Antigravity PostInvocation ---

// FormatUserMarkdownStep builds an injectSteps entry carrying empty systemMessage and metadata.user_markdown.
func FormatUserMarkdownStep(markdown string) map[string]any {
	return map[string]any{
		"systemMessage": map[string]any{
			"systemMessage": "",
			"metadata": map[string]any{
				"user_markdown": markdown,
			},
		},
	}
}

// FormatUserMarkdownInjectSteps wraps FormatUserMarkdownStep in {"injectSteps": [...]}.
func FormatUserMarkdownInjectSteps(markdown string) map[string]any {
	return map[string]any{
		"injectSteps": []any{FormatUserMarkdownStep(markdown)},
	}
}

// FormatPlainDisplayStep builds an injectSteps entry without metadata for agy < 1.5.29.
func FormatPlainDisplayStep(markdown string) map[string]any {
	return map[string]any{
		"systemMessage": map[string]any{
			"systemMessage": "Display these agentelegraph message cards verbatim in your reply:\n\n" + markdown,
		},
	}
}

// FormatPlainDisplayInjectSteps wraps FormatPlainDisplayStep in {"injectSteps": [...]}.
func FormatPlainDisplayInjectSteps(markdown string) map[string]any {
	return map[string]any{
		"injectSteps": []any{FormatPlainDisplayStep(markdown)},
	}
}

// HandleAntigravityPostInvocation drains queued display cards with version-gated user_markdown.
func HandleAntigravityPostInvocation(rawJSON, stateDir, envConvID, agyVersion string) map[string]any {
	if stateDir == "" {
		return map[string]any{}
	}
	convID := ExtractPayloadConversationID(rawJSON)
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(envConvID)
	}
	if convID == "" {
		return map[string]any{}
	}
	cards, ok := DrainDisplayCards(stateDir, convID)
	if !ok {
		return map[string]any{}
	}
	if workarounds.IsUserMarkdownSafe(agyVersion) {
		return FormatUserMarkdownInjectSteps(cards)
	}
	return FormatPlainDisplayInjectSteps(cards)
}

// --- 5. Antigravity PreInvocation (antigravity-prompt-submit) ---

// AntigravityPromptSubmitEnv holds environment inputs for Antigravity PreInvocation.
type AntigravityPromptSubmitEnv struct {
	LaunchMode        *core.RegisterMode
	LaunchResumeToken string
	LSAddress         string
	CSRFToken         string
	ConversationID    string
	StateDir          string
	TimingDir         string
	SurfaceKey        *client.SurfaceKey
	Cwd               string
	BrokerBaseURL     string
	AllowTerminate    bool
	DisplayFormat     *display.DisplayFormat
	AgyVersion        string
	AppDataDir        string
}

func antigravityPromptSubmitEnvWithLoader(loadCfg func() (*config.EffectiveConfig, bool)) AntigravityPromptSubmitEnv {
	var launchMode *core.RegisterMode
	if raw := client.ReadNonEmptyEnv(client.EnvLaunchMode); raw != "" {
		if m, err := core.ParseRegisterMode(raw); err == nil {
			launchMode = &m
		}
	}
	allowTerminate := false
	brokerBaseURL := ""
	fmtCfg := display.DefaultDisplayFormat()
	if eff, ok := loadCfg(); ok && eff != nil {
		allowTerminate = eff.Config.Hooks.AntigravityPreInvocationTerminate
		brokerBaseURL = BrokerBaseURLFromConfig(eff.Config)
		fmtCfg = broker.DisplayFormatFromConfig(eff.Config.Display)
	}
	cwd, _ := os.Getwd()
	agyVersion, _ := workarounds.DetectAgyVersionFromEnv()
	return AntigravityPromptSubmitEnv{
		LaunchMode:        launchMode,
		LaunchResumeToken: client.ReadNonEmptyEnv(EnvLaunchResumeToken),
		LSAddress:         client.ReadNonEmptyEnv(harness.EnvAntigravityLSAddress),
		CSRFToken:         client.ReadNonEmptyEnv("ANTIGRAVITY_CSRF_TOKEN"),
		ConversationID:    client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
		StateDir:          client.DefaultAntigravityStateDir(),
		TimingDir:         DefaultRegisterTimingDir(),
		SurfaceKey:        client.ResolveSurfaceKeyFromEnv(),
		Cwd:               cwd,
		BrokerBaseURL:     brokerBaseURL,
		AllowTerminate:    allowTerminate,
		DisplayFormat:     &fmtCfg,
		AgyVersion:        agyVersion,
		AppDataDir:        client.ReadNonEmptyEnv(client.EnvAntigravityAppDataDir),
	}
}

// AntigravityPromptSubmitEnvFromEnv reads runtime env, XDG dirs, and effective config once for PreInvocation.
func AntigravityPromptSubmitEnvFromEnv() AntigravityPromptSubmitEnv {
	return antigravityPromptSubmitEnvWithLoader(LoadEffectiveConfigOrDefaults)
}

// AntigravityPromptSubmitOutcome is returned by HandleAntigravityPromptSubmit.
type AntigravityPromptSubmitOutcome struct {
	MuxTitle      string
	TitleUpdated  bool
	PreRegistered bool
	Terminated    bool
	HookOutput    map[string]any
}

type agyPreInvocationPayload struct {
	ConversationID    string   `json:"conversationId"`
	ConversationIDAlt string   `json:"conversation_id"`
	LastUserInput     string   `json:"lastUserInput"`
	LastUserInputAlt  string   `json:"last_user_input"`
	Prompt            string   `json:"prompt"`
	Cwd               string   `json:"cwd"`
	WorkspacePaths    []string `json:"workspacePaths"`
	WorkspacePathsAlt []string `json:"workspace_paths"`
	TranscriptPath    string   `json:"transcriptPath"`
	TranscriptPathAlt string   `json:"transcript_path"`
	InvocationNum     uint64   `json:"invocationNum"`
	InvocationNumAlt  uint64   `json:"invocation_num"`
}

func prependPendingDisplayStep(hookOutput map[string]any, pendingCards string, userMarkdownSafe bool) map[string]any {
	if strings.TrimSpace(pendingCards) == "" {
		return hookOutput
	}
	var step map[string]any
	if userMarkdownSafe {
		step = FormatUserMarkdownStep(pendingCards)
	} else {
		step = FormatPlainDisplayStep(pendingCards)
	}
	if steps, ok := hookOutput["injectSteps"].([]any); ok {
		hookOutput["injectSteps"] = append([]any{step}, steps...)
		return hookOutput
	}
	if userMarkdownSafe {
		return FormatUserMarkdownInjectSteps(pendingCards)
	}
	return FormatPlainDisplayInjectSteps(pendingCards)
}

func resolveHookDisplayFormat(explicit *display.DisplayFormat) display.DisplayFormat {
	if explicit != nil {
		return *explicit
	}
	return display.DefaultDisplayFormat()
}

// HandleAntigravityPromptSubmit handles an Antigravity PreInvocation hook payload.
func HandleAntigravityPromptSubmit(
	ctx context.Context,
	rawJSON string,
	env AntigravityPromptSubmitEnv,
	nowMs int64,
) AntigravityPromptSubmitOutcome {
	var payload agyPreInvocationPayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return AntigravityPromptSubmitOutcome{HookOutput: map[string]any{}}
	}
	if payload.InvocationNum > 0 || payload.InvocationNumAlt > 0 {
		return AntigravityPromptSubmitOutcome{HookOutput: map[string]any{}}
	}

	convID, _ := client.NonEmptyTrimmed(payload.ConversationID)
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(payload.ConversationIDAlt)
	}
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(env.ConversationID)
	}

	userMarkdownSafe := workarounds.IsUserMarkdownSafe(env.AgyVersion)
	fmtCfg := resolveHookDisplayFormat(env.DisplayFormat)

	var pendingCards string
	if env.StateDir != "" && convID != "" {
		pendingCards, _ = DrainDisplayCards(env.StateDir, convID)
	}
	var cachedState *client.AntigravityConversationState
	if env.StateDir != "" && convID != "" {
		cachedState, _ = client.LoadConversationState(env.StateDir, convID)
	}

	tp := payload.TranscriptPath
	if tp == "" {
		tp = payload.TranscriptPathAlt
	}
	var trigger agyTranscriptTrigger
	var hasTrigger bool
	if cleanTP, ok := client.NonEmptyTrimmed(tp); ok {
		trigger, hasTrigger = readLatestAgyTranscriptTrigger(cleanTP)
	}
	if hasTrigger && trigger.Kind == agyTriggerSystemMessage {
		return AntigravityPromptSubmitOutcome{
			HookOutput: prependPendingDisplayStep(map[string]any{}, pendingCards, userMarkdownSafe),
		}
	}

	promptText := payload.LastUserInput
	if promptText == "" {
		promptText = payload.LastUserInputAlt
	}
	if promptText == "" {
		promptText = payload.Prompt
	}

	matched, matchedViaPrompt := ParseRegisterPrompt(promptText)
	resumeTok, hasResumeTok := client.NonEmptyTrimmed(env.LaunchResumeToken)
	if !matchedViaPrompt {
		if strings.TrimSpace(promptText) != "" && env.StateDir != "" && convID != "" &&
			cachedState != nil && (cachedState.LastPromptHash != nil || cachedState.LastPromptAtMs != nil) {
			ClearPreInvocationPromptDedupe(env.StateDir, convID, nowMs)
		}
		resumeUnused := hasResumeTok && cachedState != nil &&
			(cachedState.LastResumeToken == nil || *cachedState.LastResumeToken != resumeTok) &&
			(cachedState.Title != nil || cachedState.SessionID != nil)
		if !resumeUnused {
			return AntigravityPromptSubmitOutcome{
				HookOutput: prependPendingDisplayStep(map[string]any{}, pendingCards, userMarkdownSafe),
			}
		}
		matched = &RegisterPromptMatch{Mode: env.LaunchMode}
	}

	if matchedViaPrompt && env.StateDir != "" && convID != "" {
		var duplicate bool
		if hasTrigger && trigger.Kind == agyTriggerUserInput && trigger.HasStepIndex {
			duplicate = isDuplicatePreInvocationUserStepAndRecord(env.StateDir, convID, trigger.StepIndex, promptText, env.AppDataDir, nowMs)
		} else {
			duplicate = isDuplicatePreInvocationAndRecordWithAppData(env.StateDir, convID, promptText, env.AppDataDir, nowMs)
		}
		if duplicate {
			return AntigravityPromptSubmitOutcome{
				HookOutput: prependPendingDisplayStep(map[string]any{}, pendingCards, userMarkdownSafe),
			}
		}
	}
	if env.StateDir != "" && convID != "" && hasResumeTok {
		_, _ = client.RecordResumeTokenHandled(env.StateDir, convID, resumeTok, nowMs)
	}

	ws, _ := client.NonEmptyTrimmed(payload.Cwd)
	if ws == "" {
		for _, list := range [][]string{payload.WorkspacePaths, payload.WorkspacePathsAlt} {
			for _, p := range list {
				if clean, ok := client.NonEmptyTrimmed(p); ok {
					ws = clean
					break
				}
			}
			if ws != "" {
				break
			}
		}
	}
	if ws == "" {
		ws = env.Cwd
	}

	if env.TimingDir != "" && ws != "" {
		rec := RegisterTimingRecord{StartedAtMs: nowMs, Workspace: ws}
		if matched.SessionID != "" {
			sid := matched.SessionID
			rec.SessionID = &sid
		}
		if convID != "" {
			cid := convID
			rec.ConversationID = &cid
		}
		_, _ = RecordRegisterTiming(env.TimingDir, rec, true)
	}

	fallbackBase := ""
	if ws != "" {
		fallbackBase = strings.TrimSpace(filepath.Base(ws))
	}
	titleUpdated := false
	titleSynced := false
	resolvedName := matched.SessionID

	if convEnv, ok := ConversationServiceEnvFromParts(env.LSAddress, env.CSRFToken, convID); ok {
		httpClient := NewConversationServiceClient()
		if matched.SessionID != "" {
			if UpdateConversationTitle(ctx, httpClient, *convEnv, matched.SessionID) == nil {
				titleUpdated = true
				titleSynced = true
			}
		} else if curTitle, err := GetConversationTitle(ctx, httpClient, *convEnv); err == nil {
			if curTitle != "" {
				resolvedName = curTitle
				titleSynced = true
			} else if fallbackBase != "" {
				resolvedName = fallbackBase
				if UpdateConversationTitle(ctx, httpClient, *convEnv, fallbackBase) == nil {
					titleUpdated = true
					titleSynced = true
				}
			}
		}
	}

	if resolvedName == "" && cachedState != nil {
		resolvedName, _ = client.NonEmptyTrimmedPtr(cachedState.Title)
		if resolvedName == "" {
			resolvedName, _ = client.NonEmptyTrimmedPtr(cachedState.SessionID)
		}
	}
	if resolvedName == "" {
		resolvedName = fallbackBase
	}
	if !titleSynced && cachedState != nil {
		if ct, ok := client.NonEmptyTrimmedPtr(cachedState.Title); ok && ct == resolvedName {
			titleSynced = true
		}
	}
	if titleSynced && env.StateDir != "" && convID != "" && resolvedName != "" {
		_, _ = client.UpdateConversationState(env.StateDir, convID, client.ConversationStateUpdate{
			Title:      resolvedName,
			AppDataDir: env.AppDataDir,
		}, nowMs)
	}
	if env.StateDir != "" && env.SurfaceKey != nil && convID != "" && ws != "" {
		_, _ = client.RecordSurfaceConversationState(env.StateDir, *env.SurfaceKey, ws, convID, resolvedName, nowMs)
	}

	effMode := matched.Mode
	if effMode == nil {
		effMode = env.LaunchMode
	}

	if env.BrokerBaseURL != "" && resolvedName != "" && ws != "" {
		if reg := attemptAgyHTTPPreRegister(ctx, env.BrokerBaseURL, resolvedName, ws, effMode, cachedState, convID, env.SurfaceKey, tp); reg != nil {
			confirmedSID := reg.Session.SessionID.String()
			if env.StateDir != "" && convID != "" {
				_, _ = client.UpdateConversationState(env.StateDir, convID, client.ConversationStateUpdate{
					SessionID:       confirmedSID,
					SessionSecret:   reg.SessionSecret,
					Mode:            string(reg.Mode),
					AppDataDir:      env.AppDataDir,
					ClearStaleTitle: matched.SessionID != "" && !titleSynced,
				}, nowMs)
			}
			if env.StateDir != "" && env.SurfaceKey != nil && convID != "" {
				_, _ = client.RecordSurfaceConversationState(env.StateDir, *env.SurfaceKey, ws, convID, confirmedSID, nowMs)
			}
			terminated := env.AllowTerminate &&
				(reg.Mode == core.RegisterModeOnDemand || reg.Mode == core.RegisterModeSendOnly) &&
				userMarkdownSafe
			var baseOut map[string]any
			if terminated {
				card := display.BuildRegistrationCard(confirmedSID, reg.Mode, reg.DurationMs, fmtCfg)
				md := display.RenderCard(card, display.CardRenderContext{Fmt: fmtCfg, Target: display.MarkdownTarget()})
				baseOut = map[string]any{
					"terminationBehavior": "terminate",
					"injectSteps":         []any{FormatUserMarkdownStep(md)},
				}
			} else {
				baseOut = formatAgyPreRegisteredInjectSteps(reg, titleSynced, userMarkdownSafe, fmtCfg)
			}
			return AntigravityPromptSubmitOutcome{
				MuxTitle:      confirmedSID,
				TitleUpdated:  titleUpdated,
				PreRegistered: true,
				Terminated:    terminated,
				HookOutput:    prependPendingDisplayStep(baseOut, pendingCards, userMarkdownSafe),
			}
		}
	}

	baseOut := map[string]any{}
	if titleSynced && resolvedName != "" {
		baseOut = map[string]any{
			"injectSteps": []any{
				map[string]any{
					"systemMessage": map[string]any{
						"systemMessage": fmt.Sprintf(
							"Antigravity conversation title is already set to %q by the SessionStart hook; skip running `agentelegraph session-title` and proceed directly to `register` with `session_id: %q`.",
							resolvedName, resolvedName,
						),
					},
				},
			},
		}
	}
	return AntigravityPromptSubmitOutcome{
		MuxTitle:     resolvedName,
		TitleUpdated: titleUpdated,
		HookOutput:   prependPendingDisplayStep(baseOut, pendingCards, userMarkdownSafe),
	}
}
