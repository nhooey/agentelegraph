package hooks

import (
	"context"
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// ReparkContinueReason is emitted when a listen-mode Antigravity session stops without an active listener.
const ReparkContinueReason = "Re-park wait(timeout_seconds: -1) to remain in listen mode."

// StopHookBrokerTimeout bounds the Stop hook's POST /query check.
const StopHookBrokerTimeout = 1 * time.Second

// --- Shared Antigravity tool call extraction ---

type antigravityToolCall struct {
	Name string `json:"name"`
	Args any    `json:"args"`
}

type extractedAgyToolCall struct {
	tool          MCPToolKind
	isCallMCPTool bool
	outerArgs     map[string]any
	argumentsKey  string
	innerArgs     map[string]any
}

func isBrokerServerName(server string) bool {
	lower := strings.ToLower(strings.TrimSpace(server))
	return strings.Contains(lower, "agentelegraph") || lower == "broker" || strings.HasSuffix(lower, "_broker")
}

func findKeyCI(m map[string]any, candidates ...string) (string, any, bool) {
	for _, c := range candidates {
		if v, ok := m[c]; ok {
			return c, v, true
		}
	}
	for k, v := range m {
		for _, c := range candidates {
			if strings.EqualFold(k, c) {
				return k, v, true
			}
		}
	}
	return "", nil, false
}

func extractAgyBrokerToolCall(tc *antigravityToolCall, toolName string, toolInput, arguments any) (*extractedAgyToolCall, bool) {
	name := toolName
	var args any = toolInput
	if args == nil {
		args = arguments
	}
	if tc != nil {
		name = tc.Name
		args = tc.Args
	}
	trimmedName := strings.TrimSpace(name)
	if strings.EqualFold(trimmedName, "call_mcp_tool") {
		outer, ok := args.(map[string]any)
		if !ok {
			return nil, false
		}
		_, serverVal, ok := findKeyCI(outer, "ServerName", "serverName", "server_name")
		if !ok {
			return nil, false
		}
		serverStr, _ := serverVal.(string)
		if !isBrokerServerName(serverStr) {
			return nil, false
		}
		_, toolVal, ok := findKeyCI(outer, "ToolName", "toolName", "tool_name")
		if !ok {
			return nil, false
		}
		rawTool, _ := toolVal.(string)
		tool, ok := ParseMCPToolKind(strings.TrimSpace(rawTool))
		if !ok {
			return nil, false
		}
		argKey := "Arguments"
		var inner map[string]any
		if k, v, found := findKeyCI(outer, "Arguments", "arguments"); found {
			argKey = k
			inner, _ = v.(map[string]any)
		}
		return &extractedAgyToolCall{
			tool:          tool,
			isCallMCPTool: true,
			outerArgs:     outer,
			argumentsKey:  argKey,
			innerArgs:     inner,
		}, true
	}

	tool, ok := ParseMCPToolKind(trimmedName)
	if !ok {
		return nil, false
	}
	var base map[string]any
	if m, ok := args.(map[string]any); ok {
		base = m
	} else if m, ok := arguments.(map[string]any); ok {
		base = m
	}
	return &extractedAgyToolCall{
		tool:      tool,
		innerArgs: base,
	}, true
}

// ExtractPayloadConversationID extracts conversationId or conversation_id from a raw Antigravity hook JSON payload.
func ExtractPayloadConversationID(rawJSON string) string {
	var m map[string]any
	if json.Unmarshal([]byte(rawJSON), &m) != nil {
		return ""
	}
	if v, ok := nonEmptyStringField(m, "conversationId"); ok {
		return v
	}
	if v, ok := nonEmptyStringField(m, "conversation_id"); ok {
		return v
	}
	return ""
}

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
	if IsUserMarkdownSafe(agyVersion) {
		return FormatUserMarkdownInjectSteps(cards)
	}
	return FormatPlainDisplayInjectSteps(cards)
}

// --- 2. Antigravity PreToolUse (antigravity-pre-register) ---

// AntigravityPreRegisterContext holds optional env defaults for Antigravity PreToolUse patching.
type AntigravityPreRegisterContext struct {
	Workspace      string
	LaunchMode     string
	ConversationID string
	Metadata       map[string]string
}

// AntigravityPreRegisterOutcome is returned by EvaluateAntigravityPreRegister.
type AntigravityPreRegisterOutcome struct {
	Decision      HookDecision
	ResolvedTitle string
}

type agyPreToolUsePayload struct {
	ConversationID    string               `json:"conversationId"`
	ConversationIDAlt string               `json:"conversation_id"`
	Cwd               string               `json:"cwd"`
	WorkspacePaths    []string             `json:"workspacePaths"`
	WorkspacePathsAlt []string             `json:"workspace_paths"`
	ToolCall          *antigravityToolCall `json:"toolCall"`
	ToolCallAlt       *antigravityToolCall `json:"tool_call"`
	ToolName          string               `json:"tool_name"`
	ToolNameAlt       string               `json:"toolName"`
	ToolInput         any                  `json:"toolInput"`
	ToolInputAlt      any                  `json:"tool_input"`
	Arguments         any                  `json:"arguments"`
}

func (p agyPreToolUsePayload) convID() string {
	if v, ok := client.NonEmptyTrimmed(p.ConversationID); ok {
		return v
	}
	v, _ := client.NonEmptyTrimmed(p.ConversationIDAlt)
	return v
}

func (p agyPreToolUsePayload) workspace(fallback string) string {
	if v, ok := client.NonEmptyTrimmed(p.Cwd); ok {
		return v
	}
	for _, list := range [][]string{p.WorkspacePaths, p.WorkspacePathsAlt} {
		for _, ws := range list {
			if v, ok := client.NonEmptyTrimmed(ws); ok {
				return v
			}
		}
	}
	v, _ := client.NonEmptyTrimmed(fallback)
	return v
}

func (p agyPreToolUsePayload) toolCall() *antigravityToolCall {
	if p.ToolCall != nil {
		return p.ToolCall
	}
	return p.ToolCallAlt
}

func (p agyPreToolUsePayload) toolName() string {
	if p.ToolName != "" {
		return p.ToolName
	}
	return p.ToolNameAlt
}

func (p agyPreToolUsePayload) toolInput() any {
	if p.ToolInput != nil {
		return p.ToolInput
	}
	return p.ToolInputAlt
}

func matchingAgyCachedSecret(effectiveSID string, cached *AntigravityConversationState) string {
	sid, ok := client.NonEmptyTrimmed(effectiveSID)
	if !ok || cached == nil {
		return ""
	}
	cachedSID, ok := client.NonEmptyTrimmedPtr(cached.SessionID)
	if !ok || cachedSID != sid {
		return ""
	}
	sec, _ := client.NonEmptyTrimmedPtr(cached.SessionSecret)
	return sec
}

func applyAgyPatch(extracted *extractedAgyToolCall, ctx PreToolUsePatchContext) HookDecision {
	base := extracted.innerArgs
	if base == nil {
		base = map[string]any{}
	}
	patch := ComputeToolInputPatch(extracted.tool, base, ctx)
	updatedInner := ApplyToolInputPatch(base, patch)
	if updatedInner == nil {
		return AllowDecision()
	}
	if !extracted.isCallMCPTool {
		return AllowWithUpdatedInputDecision(updatedInner)
	}
	updatedOuter := make(map[string]any, len(extracted.outerArgs)+1)
	maps.Copy(updatedOuter, extracted.outerArgs)
	updatedOuter[extracted.argumentsKey] = updatedInner
	return AllowWithUpdatedInputDecision(updatedOuter)
}

// EvaluateAntigravityPreRegister evaluates an Antigravity PreToolUse payload across all 6 MCP tools.
func EvaluateAntigravityPreRegister(
	ctx context.Context,
	rawJSON string,
	convEnv *ConversationServiceEnv,
	stateDir string,
	fallbackConvID string,
	hookCtx AntigravityPreRegisterContext,
	nowMs int64,
) (AntigravityPreRegisterOutcome, error) {
	var payload agyPreToolUsePayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return AntigravityPreRegisterOutcome{}, fmt.Errorf("failed to parse hook JSON payload: %w", err)
	}
	convID := payload.convID()
	if convID == "" && convEnv != nil {
		convID = convEnv.ConversationID
	}
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(fallbackConvID)
	}
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(hookCtx.ConversationID)
	}

	var cached *AntigravityConversationState
	if stateDir != "" && convID != "" {
		cached, _ = LoadConversationState(stateDir, convID)
	}
	resolvedWS := payload.workspace(hookCtx.Workspace)
	extracted, ok := extractAgyBrokerToolCall(payload.toolCall(), payload.toolName(), payload.toolInput(), payload.Arguments)
	if !ok {
		return AntigravityPreRegisterOutcome{Decision: AllowDecision()}, nil
	}

	effectiveMode, _ := client.NonEmptyTrimmed(hookCtx.LaunchMode)
	if effectiveMode == "" && cached != nil {
		effectiveMode, _ = client.NonEmptyTrimmedPtr(cached.Mode)
	}
	adapter, _ := harness.Lookup(harness.HarnessAntigravity)

	// Non-register, non-wait tools: patch caller identity + matching cached secret only.
	if extracted.tool != MCPToolRegister && extracted.tool != MCPToolWait {
		var cachedSID string
		if cached != nil {
			cachedSID, _ = client.NonEmptyTrimmedPtr(cached.SessionID)
			if cachedSID == "" {
				cachedSID, _ = client.NonEmptyTrimmedPtr(cached.Title)
			}
		}
		dec := applyAgyPatch(extracted, PreToolUsePatchContext{
			SessionID:     cachedSID,
			SessionSecret: matchingAgyCachedSecret(cachedSID, cached),
		})
		return AntigravityPreRegisterOutcome{Decision: dec}, nil
	}

	baseArgs := extracted.innerArgs
	if baseArgs == nil {
		baseArgs = map[string]any{}
	}
	requested, _ := nonEmptyStringField(baseArgs, "session_id")
	hasRegMeta := hasRegistrationMetadataMap(baseArgs)
	cachedTitle := ""
	if cached != nil {
		cachedTitle, _ = client.NonEmptyTrimmedPtr(cached.Title)
	}

	// Plain wait without registration metadata and no cached title: inject cached secret if matching.
	if extracted.tool == MCPToolWait && !hasRegMeta && cachedTitle == "" {
		var cachedSID string
		if cached != nil {
			cachedSID, _ = client.NonEmptyTrimmedPtr(cached.SessionID)
		}
		if requested != "" && cachedSID != "" && requested != cachedSID {
			return AntigravityPreRegisterOutcome{Decision: AllowDecision()}, nil
		}
		effSID := requested
		if effSID == "" {
			effSID = cachedSID
		}
		dec := applyAgyPatch(extracted, PreToolUsePatchContext{
			SessionID:     effSID,
			SessionSecret: matchingAgyCachedSecret(effSID, cached),
			Vendor:        adapter.CanonicalVendorLabel,
			Workspace:     resolvedWS,
			Mode:          effectiveMode,
		})
		return AntigravityPreRegisterOutcome{Decision: dec}, nil
	}

	// Register or title-checked wait: query live ConversationService when configured.
	var liveFetched bool
	var liveTitle string
	var httpClient *http.Client
	if convEnv != nil {
		httpClient = NewConversationServiceClient()
		if title, err := GetConversationTitle(ctx, httpClient, *convEnv); err == nil {
			liveFetched = true
			liveTitle = title
		}
	}

	var effectiveSID string
	var resolvedTitle string
	if liveFetched {
		if liveTitle == "" && requested != "" {
			// Initialize unset conversation title to match requested session_id.
			effectiveSID = requested
			resolvedTitle = requested
			if httpClient != nil && convEnv != nil {
				if err := UpdateConversationTitle(ctx, httpClient, *convEnv, requested); err == nil && stateDir != "" {
					targetConv := convID
					if targetConv == "" {
						targetConv = convEnv.ConversationID
					}
					_, _ = RecordConversationTitle(stateDir, targetConv, requested, nowMs)
				}
			}
		} else if liveTitle == "" {
			return AntigravityPreRegisterOutcome{
				Decision: ValidateSessionNameParity(requested, "", adapter.RenameHint),
			}, nil
		} else {
			if requested != "" && requested != liveTitle {
				return AntigravityPreRegisterOutcome{
					Decision: ValidateSessionNameParity(requested, liveTitle, adapter.RenameHint),
				}, nil
			}
			effectiveSID = liveTitle
			resolvedTitle = liveTitle
			if stateDir != "" && convEnv != nil {
				targetConv := convID
				if targetConv == "" {
					targetConv = convEnv.ConversationID
				}
				_, _ = RecordConversationTitle(stateDir, targetConv, liveTitle, nowMs)
			}
		}
	} else if cachedTitle != "" {
		if requested != "" && requested != cachedTitle {
			return AntigravityPreRegisterOutcome{
				Decision: ValidateSessionNameParity(requested, cachedTitle, adapter.RenameHint),
			}, nil
		}
		effectiveSID = cachedTitle
		resolvedTitle = cachedTitle
	} else {
		effectiveSID = requested
		if effectiveSID == "" && cached != nil {
			effectiveSID, _ = client.NonEmptyTrimmedPtr(cached.SessionID)
		}
		resolvedTitle = effectiveSID
	}

	patchCtx := PreToolUsePatchContext{
		SessionID:     effectiveSID,
		SessionSecret: matchingAgyCachedSecret(effectiveSID, cached),
		Vendor:        adapter.CanonicalVendorLabel,
		Workspace:     resolvedWS,
		Mode:          effectiveMode,
	}
	if extracted.tool == MCPToolRegister {
		patchCtx.ConversationID = convID
		patchCtx.Metadata = hookCtx.Metadata
	}
	dec := applyAgyPatch(extracted, patchCtx)
	return AntigravityPreRegisterOutcome{
		Decision:      dec,
		ResolvedTitle: resolvedTitle,
	}, nil
}

// --- 3. Antigravity PostToolUse (antigravity-post-register) ---

// AntigravityPostRegisterOutcome is returned by EvaluateAntigravityPostRegister.
type AntigravityPostRegisterOutcome struct {
	RegisteredSessionID string
	Cached              bool
	HookOutput          map[string]any
}

type agyPostToolUsePayload struct {
	ConversationID    string               `json:"conversationId"`
	ConversationIDAlt string               `json:"conversation_id"`
	Cwd               string               `json:"cwd"`
	WorkspacePaths    []string             `json:"workspacePaths"`
	WorkspacePathsAlt []string             `json:"workspace_paths"`
	ToolCall          *antigravityToolCall `json:"toolCall"`
	ToolCallAlt       *antigravityToolCall `json:"tool_call"`
	ToolName          string               `json:"tool_name"`
	ToolNameAlt       string               `json:"toolName"`
	ToolInput         any                  `json:"toolInput"`
	ToolInputAlt      any                  `json:"tool_input"`
	Arguments         any                  `json:"arguments"`
	ToolResponse      any                  `json:"toolResponse"`
	ToolResponseAlt   any                  `json:"tool_response"`
	ToolOutput        any                  `json:"toolOutput"`
	ToolOutputAlt     any                  `json:"tool_output"`
	Result            any                  `json:"result"`
	ToolResult        any                  `json:"toolResult"`
	ToolResultAlt     any                  `json:"tool_result"`
	Output            any                  `json:"output"`
	Response          any                  `json:"response"`
}

// EvaluateAntigravityPostRegister caches session_id and session_secret after Antigravity register/wait.
func EvaluateAntigravityPostRegister(
	rawJSON string,
	stateDir string,
	fallbackConvID string,
	surfaceKey *SurfaceKey,
	fallbackCwd string,
	nowMs int64,
) *AntigravityPostRegisterOutcome {
	var payload agyPostToolUsePayload
	if err := json.Unmarshal([]byte(rawJSON), &payload); err != nil {
		return nil
	}
	tc := payload.ToolCall
	if tc == nil {
		tc = payload.ToolCallAlt
	}
	tname := payload.ToolName
	if tname == "" {
		tname = payload.ToolNameAlt
	}
	tinput := payload.ToolInput
	if tinput == nil {
		tinput = payload.ToolInputAlt
	}

	var extracted *extractedAgyToolCall
	if tc != nil || strings.TrimSpace(tname) != "" {
		var ok bool
		extracted, ok = extractAgyBrokerToolCall(tc, tname, tinput, payload.Arguments)
		if !ok || (extracted.tool != MCPToolRegister && extracted.tool != MCPToolWait) {
			return nil
		}
	}

	candidates := []any{
		payload.ToolResponse,
		payload.ToolResponseAlt,
		payload.ToolOutput,
		payload.ToolOutputAlt,
		payload.Result,
		payload.ToolResult,
		payload.ToolResultAlt,
		payload.Output,
		payload.Response,
	}
	var envelope map[string]any
	for _, cand := range candidates {
		if found := UnwrapToolResponseJSONMatching(cand, func(m map[string]any) bool {
			_, ok := nonEmptyStringField(m, "session_secret")
			return ok
		}); found != nil {
			envelope = found
			break
		}
	}
	if envelope == nil {
		return nil
	}
	sessionSecret, ok := nonEmptyStringField(envelope, "session_secret")
	if !ok {
		return nil
	}

	convID, _ := client.NonEmptyTrimmed(payload.ConversationID)
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(payload.ConversationIDAlt)
	}
	if convID == "" {
		convID, _ = client.NonEmptyTrimmed(fallbackConvID)
	}
	var cachedState *AntigravityConversationState
	if stateDir != "" && convID != "" {
		cachedState, _ = LoadConversationState(stateDir, convID)
	}

	// Resolve registered session ID.
	var registeredID string
	if sess, ok := envelope["session"].(map[string]any); ok {
		registeredID, _ = nonEmptyStringField(sess, "session_id")
	}
	if registeredID == "" {
		registeredID, _ = nonEmptyStringField(envelope, "session_id")
	}
	if registeredID == "" && extracted != nil && extracted.innerArgs != nil {
		registeredID, _ = nonEmptyStringField(extracted.innerArgs, "session_id")
	}
	if registeredID == "" {
		if m, ok := tinput.(map[string]any); ok {
			registeredID, _ = nonEmptyStringField(m, "session_id")
		}
	}
	if registeredID == "" {
		if msgs, ok := envelope["messages"].([]any); ok && len(msgs) > 0 {
			if first, ok := msgs[0].(map[string]any); ok {
				registeredID, _ = nonEmptyStringField(first, "to_session")
			}
		}
	}
	if registeredID == "" && cachedState != nil {
		registeredID, _ = client.NonEmptyTrimmedPtr(cachedState.SessionID)
		if registeredID == "" {
			registeredID, _ = client.NonEmptyTrimmedPtr(cachedState.Title)
		}
	}
	if registeredID == "" {
		return nil
	}

	mode, _ := nonEmptyStringField(envelope, "mode")
	if mode == "" && extracted != nil && extracted.innerArgs != nil {
		mode, _ = nonEmptyStringField(extracted.innerArgs, "mode")
	}

	cached := false
	if stateDir != "" && convID != "" {
		if st, err := UpdateConversationState(stateDir, convID, ConversationStateUpdate{
			SessionID:     registeredID,
			SessionSecret: sessionSecret,
			Mode:          mode,
			AppDataDir:    client.ReadNonEmptyEnv(EnvAntigravityAppDataDir),
		}, nowMs); err == nil && st != nil {
			cached = true
		}
	}

	effectiveCwd, _ := client.NonEmptyTrimmed(payload.Cwd)
	if effectiveCwd == "" {
		for _, list := range [][]string{payload.WorkspacePaths, payload.WorkspacePathsAlt} {
			for _, ws := range list {
				if clean, ok := client.NonEmptyTrimmed(ws); ok {
					effectiveCwd = clean
					break
				}
			}
			if effectiveCwd != "" {
				break
			}
		}
	}
	if effectiveCwd == "" {
		effectiveCwd = fallbackCwd
	}
	if stateDir != "" && surfaceKey != nil && effectiveCwd != "" && convID != "" {
		_, _ = RecordSurfaceConversationState(stateDir, *surfaceKey, effectiveCwd, convID, registeredID, nowMs)
	}

	return &AntigravityPostRegisterOutcome{
		RegisteredSessionID: registeredID,
		Cached:              cached,
		HookOutput:          map[string]any{},
	}
}

// --- 4. Antigravity SessionStart (antigravity-session-start) ---

// AntigravitySessionStartEnv holds environment inputs for Antigravity SessionStart.
type AntigravitySessionStartEnv struct {
	LaunchName     string
	LaunchMode     *core.RegisterMode
	LSAddress      string
	CSRFToken      string
	ConversationID string
	StateDir       string
	SurfaceKey     *SurfaceKey
	Cwd            string
	BrokerBaseURL  string
	AgyVersion     string
	AppDataDir     string
}

// AntigravitySessionStartEnvFromEnv reads Antigravity SessionStart env from process environment & config.
func AntigravitySessionStartEnvFromEnv() AntigravitySessionStartEnv {
	var launchMode *core.RegisterMode
	if raw := client.ReadNonEmptyEnv(client.EnvLaunchMode); raw != "" {
		if m, err := core.ParseRegisterMode(raw); err == nil {
			launchMode = &m
		}
	}
	cwd, _ := os.Getwd()
	return AntigravitySessionStartEnv{
		LaunchName:     client.ReadNonEmptyEnv(client.EnvLaunchName),
		LaunchMode:     launchMode,
		LSAddress:      client.ReadNonEmptyEnv(harness.EnvAntigravityLSAddress),
		CSRFToken:      client.ReadNonEmptyEnv("ANTIGRAVITY_CSRF_TOKEN"),
		ConversationID: client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
		StateDir:       DefaultAntigravityStateDir(),
		SurfaceKey:     ResolveSurfaceKeyFromEnv(),
		Cwd:            cwd,
		BrokerBaseURL:  ResolveBrokerBaseURLFromConfig(),
		AgyVersion:     DetectAgyVersionFromEnv(),
		AppDataDir:     client.ReadNonEmptyEnv(EnvAntigravityAppDataDir),
	}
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

func formatAgyPreRegisteredInjectSteps(resp *broker.RegisterResponse, titleSynced, userMarkdownSafe bool) map[string]any {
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

	fmtCfg := EffectiveDisplayFormat()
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
	cached *AntigravityConversationState,
	conversationID string,
	surfaceKey *SurfaceKey,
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

	var state *AntigravityConversationState
	if env.StateDir != "" && convID != "" {
		state, _ = LoadConversationState(env.StateDir, convID)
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
					_, _ = RecordConversationTitle(env.StateDir, convEnv.ConversationID, launchName, nowMs)
				}
			}
		} else if !titleSynced {
			if liveTitle, err := GetConversationTitle(ctx, httpClient, *convEnv); err == nil && liveTitle != "" {
				if env.StateDir != "" {
					state, _ = RecordConversationTitle(env.StateDir, convEnv.ConversationID, liveTitle, nowMs)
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
		_, _ = RecordSurfaceConversationState(env.StateDir, *env.SurfaceKey, ws, convID, candidateSID, nowMs)
	}

	if env.BrokerBaseURL != "" && candidateSID != "" && ws != "" {
		if reg := attemptAgyHTTPPreRegister(ctx, env.BrokerBaseURL, candidateSID, ws, env.LaunchMode, state, convID, env.SurfaceKey, tp); reg != nil {
			confirmedSID := reg.Session.SessionID.String()
			if env.StateDir != "" && convID != "" {
				_, _ = UpdateConversationState(env.StateDir, convID, ConversationStateUpdate{
					SessionID:     confirmedSID,
					SessionSecret: reg.SessionSecret,
					Mode:          string(reg.Mode),
					AppDataDir:    env.AppDataDir,
				}, nowMs)
			}
			if env.StateDir != "" && env.SurfaceKey != nil && convID != "" {
				_, _ = RecordSurfaceConversationState(env.StateDir, *env.SurfaceKey, ws, convID, confirmedSID, nowMs)
			}
			return AntigravitySessionStartOutcome{
				MuxTitle:     confirmedSID,
				TitleUpdated: titleUpdated,
				HookOutput:   formatAgyPreRegisteredInjectSteps(reg, titleSynced, IsUserMarkdownSafe(env.AgyVersion)),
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
	SurfaceKey        *SurfaceKey
	Cwd               string
	BrokerBaseURL     string
	AllowTerminate    bool
	AgyVersion        string
	AppDataDir        string
}

// AntigravityPromptSubmitEnvFromEnv reads runtime env, XDG dirs, and effective config for PreInvocation.
func AntigravityPromptSubmitEnvFromEnv() AntigravityPromptSubmitEnv {
	var launchMode *core.RegisterMode
	if raw := client.ReadNonEmptyEnv(client.EnvLaunchMode); raw != "" {
		if m, err := core.ParseRegisterMode(raw); err == nil {
			launchMode = &m
		}
	}
	allowTerminate := false
	if eff, err := config.LoadFromEnvironment(nil, config.FlagOverrides{}); err == nil {
		allowTerminate = eff.Config.Hooks.AntigravityPreInvocationTerminate
	}
	cwd, _ := os.Getwd()
	return AntigravityPromptSubmitEnv{
		LaunchMode:        launchMode,
		LaunchResumeToken: client.ReadNonEmptyEnv(EnvLaunchResumeToken),
		LSAddress:         client.ReadNonEmptyEnv(harness.EnvAntigravityLSAddress),
		CSRFToken:         client.ReadNonEmptyEnv("ANTIGRAVITY_CSRF_TOKEN"),
		ConversationID:    client.ReadNonEmptyEnv(harness.EnvAntigravityConversationID),
		StateDir:          DefaultAntigravityStateDir(),
		TimingDir:         DefaultRegisterTimingDir(),
		SurfaceKey:        ResolveSurfaceKeyFromEnv(),
		Cwd:               cwd,
		BrokerBaseURL:     ResolveBrokerBaseURLFromConfig(),
		AllowTerminate:    allowTerminate,
		AgyVersion:        DetectAgyVersionFromEnv(),
		AppDataDir:        client.ReadNonEmptyEnv(EnvAntigravityAppDataDir),
	}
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

	userMarkdownSafe := IsUserMarkdownSafe(env.AgyVersion)
	var pendingCards string
	if env.StateDir != "" && convID != "" {
		pendingCards, _ = DrainDisplayCards(env.StateDir, convID)
	}
	var cachedState *AntigravityConversationState
	if env.StateDir != "" && convID != "" {
		cachedState, _ = LoadConversationState(env.StateDir, convID)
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
		if IsDuplicatePreInvocationAndRecord(env.StateDir, convID, promptText, nowMs) {
			return AntigravityPromptSubmitOutcome{
				HookOutput: prependPendingDisplayStep(map[string]any{}, pendingCards, userMarkdownSafe),
			}
		}
	}
	if env.StateDir != "" && convID != "" && hasResumeTok {
		_, _ = RecordResumeTokenHandled(env.StateDir, convID, resumeTok, nowMs)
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
		_, _ = RecordConversationTitle(env.StateDir, convID, resolvedName, nowMs)
	}
	if env.StateDir != "" && env.SurfaceKey != nil && convID != "" && ws != "" {
		_, _ = RecordSurfaceConversationState(env.StateDir, *env.SurfaceKey, ws, convID, resolvedName, nowMs)
	}

	effMode := matched.Mode
	if effMode == nil {
		effMode = env.LaunchMode
	}
	tp := payload.TranscriptPath
	if tp == "" {
		tp = payload.TranscriptPathAlt
	}

	if env.BrokerBaseURL != "" && resolvedName != "" && ws != "" {
		if reg := attemptAgyHTTPPreRegister(ctx, env.BrokerBaseURL, resolvedName, ws, effMode, cachedState, convID, env.SurfaceKey, tp); reg != nil {
			confirmedSID := reg.Session.SessionID.String()
			if env.StateDir != "" && convID != "" {
				if matched.SessionID != "" && !titleSynced {
					_, _ = RecordRegistrationCredentialsClearingStaleTitle(env.StateDir, convID, confirmedSID, reg.SessionSecret, string(reg.Mode), nowMs)
				} else {
					_, _ = UpdateConversationState(env.StateDir, convID, ConversationStateUpdate{
						SessionID:     confirmedSID,
						SessionSecret: reg.SessionSecret,
						Mode:          string(reg.Mode),
						AppDataDir:    env.AppDataDir,
					}, nowMs)
				}
			}
			if env.StateDir != "" && env.SurfaceKey != nil && convID != "" {
				_, _ = RecordSurfaceConversationState(env.StateDir, *env.SurfaceKey, ws, convID, confirmedSID, nowMs)
			}
			terminated := env.AllowTerminate &&
				(reg.Mode == core.RegisterModeOnDemand || reg.Mode == core.RegisterModeSendOnly) &&
				userMarkdownSafe
			var baseOut map[string]any
			if terminated {
				fmtCfg := EffectiveDisplayFormat()
				card := display.BuildRegistrationCard(confirmedSID, reg.Mode, reg.DurationMs, fmtCfg)
				md := display.RenderCard(card, display.CardRenderContext{Fmt: fmtCfg, Target: display.MarkdownTarget()})
				baseOut = map[string]any{
					"terminationBehavior": "terminate",
					"injectSteps":         []any{FormatUserMarkdownStep(md)},
				}
			} else {
				baseOut = formatAgyPreRegisteredInjectSteps(reg, titleSynced, userMarkdownSafe)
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
	SurfaceKey        *SurfaceKey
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
		if st, ok := LoadConversationState(stopCtx.StateDir, convID); ok {
			if sid, ok := client.NonEmptyTrimmedPtr(st.SessionID); ok {
				return sid
			}
			if title, ok := client.NonEmptyTrimmedPtr(st.Title); ok {
				return title
			}
		}
	}
	if stopCtx.StateDir != "" && stopCtx.SurfaceKey != nil && stopCtx.Cwd != "" {
		if surf, ok := LoadSurfaceConversationState(stopCtx.StateDir, *stopCtx.SurfaceKey, stopCtx.Cwd); ok {
			if st, ok := LoadConversationState(stopCtx.StateDir, surf.ConversationID); ok {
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
