package hooks

import (
	"context"
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"strings"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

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
	args := toolInput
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

func matchingAgyCachedSecret(effectiveSID string, cached *client.AntigravityConversationState) string {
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

	var cached *client.AntigravityConversationState
	if stateDir != "" && convID != "" {
		cached, _ = client.LoadConversationState(stateDir, convID)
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
					_, _ = client.UpdateConversationState(stateDir, targetConv, client.ConversationStateUpdate{
						Title:      requested,
						AppDataDir: client.ReadNonEmptyEnv(client.EnvAntigravityAppDataDir),
					}, nowMs)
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
				_, _ = client.UpdateConversationState(stateDir, targetConv, client.ConversationStateUpdate{
					Title:      liveTitle,
					AppDataDir: client.ReadNonEmptyEnv(client.EnvAntigravityAppDataDir),
				}, nowMs)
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
	surfaceKey *client.SurfaceKey,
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
	var cachedState *client.AntigravityConversationState
	if stateDir != "" && convID != "" {
		cachedState, _ = client.LoadConversationState(stateDir, convID)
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
		if st, err := client.UpdateConversationState(stateDir, convID, client.ConversationStateUpdate{
			SessionID:     registeredID,
			SessionSecret: sessionSecret,
			Mode:          mode,
			AppDataDir:    client.ReadNonEmptyEnv(client.EnvAntigravityAppDataDir),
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
		_, _ = client.RecordSurfaceConversationState(stateDir, *surfaceKey, effectiveCwd, convID, registeredID, nowMs)
	}

	return &AntigravityPostRegisterOutcome{
		RegisteredSessionID: registeredID,
		Cached:              cached,
		HookOutput:          map[string]any{},
	}
}
