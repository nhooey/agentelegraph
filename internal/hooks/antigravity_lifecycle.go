package hooks

import (
	"context"
	"encoding/json"
	"fmt"
	"maps"
	"os"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
	"github.com/nhooey/agentelegraph/internal/workarounds"
)

// ReparkContinueReason is emitted when a listen-mode Antigravity session stops without an active listener.
const ReparkContinueReason = "Re-park wait(timeout_seconds: -1) to remain in listen mode."

// StopHookBrokerTimeout bounds the Stop hook's POST /query check.
const StopHookBrokerTimeout = 1 * time.Second

// --- 4. Antigravity SessionStart (antigravity-session-start) ---

// AntigravitySessionStartEnv holds environment inputs for Antigravity SessionStart.
type AntigravitySessionStartEnv struct {
	LaunchName     string
	LaunchMode     *core.RegisterMode
	LSAddress      string
	CSRFToken      string
	ConversationID string
	StateDir       string
	SurfaceKey     *client.SurfaceKey
	Cwd            string
	BrokerBaseURL  string
	DisplayFormat  *display.DisplayFormat
	AgyVersion     string
	AppDataDir     string
}

func antigravitySessionStartEnvWithLoader(loadCfg func() (*config.EffectiveConfig, bool)) AntigravitySessionStartEnv {
	var launchMode *core.RegisterMode
	if raw := client.ReadNonEmptyEnv(client.EnvLaunchMode); raw != "" {
		if m, err := core.ParseRegisterMode(raw); err == nil {
			launchMode = &m
		}
	}
	brokerBaseURL := ""
	fmtCfg := display.DefaultDisplayFormat()
	if eff, ok := loadCfg(); ok && eff != nil {
		brokerBaseURL = BrokerBaseURLFromConfig(eff.Config)
		fmtCfg = broker.DisplayFormatFromConfig(eff.Config.Display)
	}
	cwd, _ := os.Getwd()
	agyVersion, _ := workarounds.DetectAgyVersionFromEnv()
	return AntigravitySessionStartEnv{
		LaunchName:     client.ReadNonEmptyEnv(client.EnvLaunchName),
		LaunchMode:     launchMode,
		LSAddress:      client.ReadNonEmptyEnv(harness.EnvAntigravityLSAddress),
		CSRFToken:      client.ReadNonEmptyEnv("ANTIGRAVITY_CSRF_TOKEN"),
		ConversationID: client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
		StateDir:       client.DefaultAntigravityStateDir(),
		SurfaceKey:     client.ResolveSurfaceKeyFromEnv(),
		Cwd:            cwd,
		BrokerBaseURL:  brokerBaseURL,
		DisplayFormat:  &fmtCfg,
		AgyVersion:     agyVersion,
		AppDataDir:     client.ReadNonEmptyEnv(client.EnvAntigravityAppDataDir),
	}
}

// AntigravitySessionStartEnvFromEnv reads Antigravity SessionStart env from process environment & config once.
func AntigravitySessionStartEnvFromEnv() AntigravitySessionStartEnv {
	return antigravitySessionStartEnvWithLoader(LoadEffectiveConfigOrDefaults)
}

// AntigravitySessionStartOutcome is returned by HandleAntigravitySessionStart.
type AntigravitySessionStartOutcome struct {
	MuxTitle     string
	TitleUpdated bool
	HookOutput   map[string]any
}

type agySessionStartPayload struct {
	ConversationID    string   `json:"conversationId"`
	ConversationIDAlt string   `json:"conversation_id"`
	LastUserInput     string   `json:"lastUserInput"`
	LastUserInputAlt  string   `json:"last_user_input"`
	Cwd               string   `json:"cwd"`
	WorkspacePaths    []string `json:"workspacePaths"`
	WorkspacePathsAlt []string `json:"workspace_paths"`
	TranscriptPath    string   `json:"transcriptPath"`
	TranscriptPathAlt string   `json:"transcript_path"`
}

func formatActivePeersSummary(resp *broker.RegisterResponse) string {
	var others []string
	for _, peer := range resp.ActivePeers {
		if peer.SessionID == resp.Session.SessionID {
			continue
		}
		others = append(others, fmt.Sprintf("%s (%s, %s)", peer.SessionID.String(), peer.Vendor.String(), string(peer.Mode)))
	}
	if len(others) == 0 {
		return "none"
	}
	return strings.Join(others, ", ")
}

func formatAgyPreRegisteredInjectSteps(resp *broker.RegisterResponse, titleSynced, userMarkdownSafe bool, fmtCfg display.DisplayFormat) map[string]any {
	sid := resp.Session.SessionID.String()
	mode := string(resp.Mode)
	peers := formatActivePeersSummary(resp)

	var guidance string
	switch {
	case titleSynced && resp.Mode == core.RegisterModeListen:
		guidance = "Antigravity conversation title is already synchronized; skip running `agentelegraph session-title`. Skip calling `register` and proceed directly to a single `wait(timeout_seconds: -1)` call."
	case titleSynced:
		guidance = "Antigravity conversation title is already synchronized; skip running `agentelegraph session-title`. Skip calling `register` completely; this session is already registered."
	case resp.Mode == core.RegisterModeListen:
		guidance = fmt.Sprintf("Skip calling `register` completely; run `agentelegraph session-title --set %q` (with `BypassSandbox: true`) and `wait(timeout_seconds: -1)` in parallel in this single turn (hooks inject `session_id`, `vendor`, `workspace`, `mode`, and `session_secret` automatically).", sid)
	default:
		guidance = fmt.Sprintf("Skip calling `register` completely; this session is already registered. Run `agentelegraph session-title --set %q` (with `BypassSandbox: true`) to synchronize the Antigravity conversation title.", sid)
	}

	msg := fmt.Sprintf("Session already pre-registered with agentelegraph as %q (mode: %s, unread_count: %d, active_peers: %s). %s",
		sid, mode, resp.UnreadCount, peers, guidance)

	var userMD string
	if resp.Rendered != nil && strings.TrimSpace(*resp.Rendered) != "" {
		userMD = strings.TrimSpace(*resp.Rendered)
	} else {
		card := display.BuildRegistrationCard(sid, resp.Mode, resp.DurationMs, fmtCfg)
		userMD = display.RenderCard(card, display.CardRenderContext{Fmt: fmtCfg, Target: display.MarkdownTarget()})
	}

	var step map[string]any
	if userMarkdownSafe && userMD != "" {
		step = map[string]any{
			"systemMessage": map[string]any{
				"systemMessage": msg,
				"metadata": map[string]any{
					"user_markdown": userMD,
				},
			},
		}
	} else {
		if userMD != "" && fmtCfg.ProgrammaticRender != display.ProgrammaticRenderAlways {
			msg += "\nDisplay this registration status verbatim once in your final reply:\n" + userMD
		}
		step = map[string]any{
			"systemMessage": map[string]any{
				"systemMessage": msg,
			},
		}
	}
	return map[string]any{"injectSteps": []any{step}}
}

func attemptAgyHTTPPreRegister(
	ctx context.Context,
	brokerBaseURL string,
	sessionID string,
	workspace string,
	mode *core.RegisterMode,
	cached *client.AntigravityConversationState,
	conversationID string,
	surfaceKey *client.SurfaceKey,
	transcriptPath string,
) *broker.RegisterResponse {
	if brokerBaseURL == "" || sessionID == "" || workspace == "" {
		return nil
	}
	var secretPtr *string
	if cached != nil {
		if csid, ok := client.NonEmptyTrimmedPtr(cached.SessionID); ok && csid == sessionID {
			if sec, ok := client.NonEmptyTrimmedPtr(cached.SessionSecret); ok {
				secretPtr = &sec
			}
		}
	}
	effMode := mode
	if effMode == nil && cached != nil {
		if raw, ok := client.NonEmptyTrimmedPtr(cached.Mode); ok {
			if parsed, err := core.ParseRegisterMode(raw); err == nil {
				effMode = &parsed
			}
		}
	}
	rawMeta := map[string]string{}
	if surfaceKey != nil {
		maps.Copy(rawMeta, surfaceKey.ToMetadata())
	}
	if tp, ok := client.NonEmptyTrimmed(transcriptPath); ok {
		rawMeta["transcript_path"] = tp
	}
	var convIDPtr *string
	if cid := NormalizeInjectableConversationID(conversationID); cid != "" {
		convIDPtr = &cid
	}
	supportsChannel := false
	params := broker.RegisterParams{
		SessionID:             &sessionID,
		Vendor:                "antigravity",
		Workspace:             workspace,
		ConversationID:        convIDPtr,
		Metadata:              SanitizeSafeMetadata(rawMeta),
		SupportsClaudeChannel: &supportsChannel,
		SessionSecret:         secretPtr,
		Mode:                  effMode,
	}
	c := client.FromBaseURL(brokerBaseURL, client.DefaultRegisterTimeout)
	resp, err := c.RegisterSession(ctx, params)
	if err != nil || !resp.IsSuccess() || resp.Data == nil {
		return nil
	}
	reg := resp.Data.Data
	return &reg
}

// HandleAntigravitySessionStart handles an Antigravity SessionStart hook payload.
func HandleAntigravitySessionStart(
	ctx context.Context,
	rawJSON string,
	env AntigravitySessionStartEnv,
	nowMs int64,
) AntigravitySessionStartOutcome {
	var payload agySessionStartPayload
	_ = json.Unmarshal([]byte(rawJSON), &payload)

	convID, _ := client.NonEmptyTrimmed(payload.ConversationID)
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(payload.ConversationIDAlt)
	}
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(env.ConversationID)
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

	tp := payload.TranscriptPath
	if tp == "" {
		tp = payload.TranscriptPathAlt
	}

	var state *client.AntigravityConversationState
	if env.StateDir != "" && convID != "" {
		state, _ = client.LoadConversationState(env.StateDir, convID)
	}

	launchName, hasLaunchName := client.NonEmptyTrimmed(env.LaunchName)
	cachedTitle := ""
	if state != nil {
		cachedTitle, _ = client.NonEmptyTrimmedPtr(state.Title)
	}

	titleUpdated := false
	titleSynced := !hasLaunchName && cachedTitle != ""

	convEnv, hasConvEnv := ConversationServiceEnvFromParts(env.LSAddress, env.CSRFToken, convID)
	if hasConvEnv {
		httpClient := NewConversationServiceClient()
		if hasLaunchName {
			if curTitle, err := GetConversationTitle(ctx, httpClient, *convEnv); err == nil {
				if curTitle == launchName {
					titleSynced = true
				} else if UpdateConversationTitle(ctx, httpClient, *convEnv, launchName) == nil {
					titleUpdated = true
					titleSynced = true
				}
				if titleSynced && env.StateDir != "" {
					_, _ = client.UpdateConversationState(env.StateDir, convEnv.ConversationID, client.ConversationStateUpdate{
						Title:      launchName,
						AppDataDir: env.AppDataDir,
					}, nowMs)
				}
			}
		} else if !titleSynced {
			if liveTitle, err := GetConversationTitle(ctx, httpClient, *convEnv); err == nil && liveTitle != "" {
				if env.StateDir != "" {
					state, _ = client.UpdateConversationState(env.StateDir, convEnv.ConversationID, client.ConversationStateUpdate{
						Title:      liveTitle,
						AppDataDir: env.AppDataDir,
					}, nowMs)
				}
				titleSynced = true
				cachedTitle = liveTitle
			}
		}
	}

	candidateSID := launchName
	if candidateSID == "" {
		candidateSID = cachedTitle
	}
	if candidateSID == "" && state != nil {
		candidateSID, _ = client.NonEmptyTrimmedPtr(state.SessionID)
	}

	if env.StateDir != "" && env.SurfaceKey != nil && convID != "" && ws != "" {
		_, _ = client.RecordSurfaceConversationState(env.StateDir, *env.SurfaceKey, ws, convID, candidateSID, nowMs)
	}

	fmtCfg := resolveHookDisplayFormat(env.DisplayFormat)
	if env.BrokerBaseURL != "" && candidateSID != "" && ws != "" {
		if reg := attemptAgyHTTPPreRegister(ctx, env.BrokerBaseURL, candidateSID, ws, env.LaunchMode, state, convID, env.SurfaceKey, tp); reg != nil {
			confirmedSID := reg.Session.SessionID.String()
			if env.StateDir != "" && convID != "" {
				_, _ = client.UpdateConversationState(env.StateDir, convID, client.ConversationStateUpdate{
					SessionID:     confirmedSID,
					SessionSecret: reg.SessionSecret,
					Mode:          string(reg.Mode),
					AppDataDir:    env.AppDataDir,
				}, nowMs)
			}
			if env.StateDir != "" && env.SurfaceKey != nil && convID != "" {
				_, _ = client.RecordSurfaceConversationState(env.StateDir, *env.SurfaceKey, ws, convID, confirmedSID, nowMs)
			}
			return AntigravitySessionStartOutcome{
				MuxTitle:     confirmedSID,
				TitleUpdated: titleUpdated,
				HookOutput:   formatAgyPreRegisteredInjectSteps(reg, titleSynced, workarounds.IsUserMarkdownSafe(env.AgyVersion), fmtCfg),
			}
		}
	}

	if hasLaunchName {
		out := map[string]any{}
		if titleSynced {
			out = map[string]any{
				"injectSteps": []any{
					map[string]any{
						"systemMessage": map[string]any{
							"systemMessage": fmt.Sprintf(
								"Antigravity conversation title is already set to %q by the SessionStart hook; skip running `agentelegraph session-title` and proceed directly to `register` with `session_id: %q`.",
								launchName, launchName,
							),
						},
					},
				},
			}
		}
		return AntigravitySessionStartOutcome{
			MuxTitle:     launchName,
			TitleUpdated: titleUpdated,
			HookOutput:   out,
		}
	}

	if candidateSID != "" {
		return AntigravitySessionStartOutcome{
			MuxTitle:   candidateSID,
			HookOutput: map[string]any{},
		}
	}
	return AntigravitySessionStartOutcome{HookOutput: map[string]any{}}
}

// --- 6. Antigravity Stop (antigravity-stop) ---

// AntigravityStopPayload is the subset of Antigravity Stop hook stdin JSON evaluated by the guardrail.
type AntigravityStopPayload struct {
	ConversationID        string `json:"conversation_id"`
	ConversationIDAlt     string `json:"conversationId"`
	TerminationReason     string `json:"termination_reason"`
	TerminationReasonAlt  string `json:"terminationReason"`
	FullyIdle             *bool  `json:"fully_idle"`
	FullyIdleAlt          *bool  `json:"fullyIdle"`
	ContinuationActive    *bool  `json:"continuation_active"`
	ContinuationActiveAlt *bool  `json:"continuationActive"`
	StopHookActive        *bool  `json:"stop_hook_active"`
	StopHookActiveAlt     *bool  `json:"stopHookActive"`
}

func (p AntigravityStopPayload) convID() string {
	if v, ok := client.NonEmptyTrimmed(p.ConversationID); ok {
		return v
	}
	v, _ := client.NonEmptyTrimmed(p.ConversationIDAlt)
	return v
}

func (p AntigravityStopPayload) termReason() string {
	if p.TerminationReason != "" {
		return p.TerminationReason
	}
	return p.TerminationReasonAlt
}

func (p AntigravityStopPayload) isFullyIdle() bool {
	if p.FullyIdle != nil {
		return *p.FullyIdle
	}
	return p.FullyIdleAlt != nil && *p.FullyIdleAlt
}

func (p AntigravityStopPayload) isContinuationFalse() bool {
	if p.ContinuationActive != nil {
		return !*p.ContinuationActive
	}
	return p.ContinuationActiveAlt != nil && !*p.ContinuationActiveAlt
}

func (p AntigravityStopPayload) isStopHookActive() bool {
	if p.StopHookActive != nil && *p.StopHookActive {
		return true
	}
	return p.StopHookActiveAlt != nil && *p.StopHookActiveAlt
}

// PayloadEligibleForRepark reports whether payload satisfies every non-broker precondition for re-parking.
func PayloadEligibleForRepark(p AntigravityStopPayload) bool {
	return p.termReason() == "NO_TOOL_CALL" &&
		p.isFullyIdle() &&
		p.isContinuationFalse() &&
		!p.isStopHookActive()
}

// DecideAntigravityStopAction purely decides whether to allow stop or emit a single re-park continuation.
func DecideAntigravityStopAction(enabled bool, p AntigravityStopPayload, session *query.SessionQueryRow) map[string]any {
	if !enabled || !PayloadEligibleForRepark(p) || session == nil {
		return map[string]any{}
	}
	if session.Mode != core.RegisterModeListen || session.Status == core.RecipientStatusListening {
		return map[string]any{}
	}
	return map[string]any{
		"decision": "continue",
		"reason":   ReparkContinueReason,
	}
}

// AntigravityStopContext holds inputs for evaluating the Antigravity Stop hook against the local broker.
type AntigravityStopContext struct {
	Enabled           bool
	StateDir          string
	EnvConversationID string
	SurfaceKey        *client.SurfaceKey
	Cwd               string
	LaunchName        string
	BrokerClient      *client.BrokerClient
}

// HandleAntigravityStop evaluates the opt-in Antigravity Stop hook, failing open ({}) on any mismatch or error.
func HandleAntigravityStop(ctx context.Context, rawJSON string, stopCtx AntigravityStopContext) map[string]any {
	if !stopCtx.Enabled {
		return map[string]any{}
	}
	var payload AntigravityStopPayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return map[string]any{}
	}
	if !PayloadEligibleForRepark(payload) {
		return map[string]any{}
	}
	sessionID := resolveStopSessionID(payload, stopCtx)
	if sessionID == "" || stopCtx.BrokerClient == nil {
		return map[string]any{}
	}
	resp, err := stopCtx.BrokerClient.Query(ctx, query.Query{
		View: query.QueryViewSessions,
		Sessions: &query.SessionSelector{
			SessionID: &sessionID,
		},
	})
	if err != nil || !resp.IsSuccess() || resp.Data == nil {
		return map[string]any{}
	}
	var matched *query.SessionQueryRow
	for i := range resp.Data.Data.Sessions {
		if resp.Data.Data.Sessions[i].SessionID.String() == sessionID {
			matched = &resp.Data.Data.Sessions[i]
			break
		}
	}
	return DecideAntigravityStopAction(stopCtx.Enabled, payload, matched)
}

func resolveStopSessionID(payload AntigravityStopPayload, stopCtx AntigravityStopContext) string {
	convID := payload.convID()
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(stopCtx.EnvConversationID)
	}
	if stopCtx.StateDir != "" && convID != "" {
		if st, ok := client.LoadConversationState(stopCtx.StateDir, convID); ok {
			if sid, ok := client.NonEmptyTrimmedPtr(st.SessionID); ok {
				return sid
			}
			if title, ok := client.NonEmptyTrimmedPtr(st.Title); ok {
				return title
			}
		}
	}
	if stopCtx.StateDir != "" && stopCtx.SurfaceKey != nil && stopCtx.Cwd != "" {
		if surf, ok := client.LoadSurfaceConversationState(stopCtx.StateDir, *stopCtx.SurfaceKey, stopCtx.Cwd); ok {
			if st, ok := client.LoadConversationState(stopCtx.StateDir, surf.ConversationID); ok {
				if sid, ok := client.NonEmptyTrimmedPtr(st.SessionID); ok {
					return sid
				}
				if title, ok := client.NonEmptyTrimmedPtr(st.Title); ok {
					return title
				}
			}
			if sid, ok := client.NonEmptyTrimmedPtr(surf.SessionID); ok {
				return sid
			}
		}
	}
	name, _ := client.NonEmptyTrimmed(stopCtx.LaunchName)
	return name
}
