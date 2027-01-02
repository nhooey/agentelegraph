package hooks

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"strings"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

var transcriptTailWindows = []int64{65_536, 262_144, 1_048_576}

const transcriptHeadFallbackWindow int64 = 65_536

func buildAdditionalContextHookOutput(hookEventName string, ctxObj map[string]any) map[string]any {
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

func buildPreRegisteredContextHookOutput(vendor, hookEventName string, reg *broker.RegisterResponse, workspace string) map[string]any {
	peers := make([]map[string]any, 0, len(reg.ActivePeers))
	for _, peer := range reg.ActivePeers {
		peers = append(peers, map[string]any{
			"session_id": peer.SessionID.String(),
			"vendor":     peer.Vendor.String(),
			"mode":       string(peer.Mode),
		})
	}
	return buildAdditionalContextHookOutput(hookEventName, map[string]any{
		"vendor":         vendor,
		"session_id":     reg.Session.SessionID.String(),
		"mode":           string(reg.Mode),
		"workspace":      workspace,
		"pre_registered": true,
		"unread_count":   reg.UnreadCount,
		"active_peers":   peers,
	})
}

func readBoundedJSONLTitle(path string, extract func([]byte, bool) string) (string, error) {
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
		if title := extract(buf[:n], offset == 0); title != "" {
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
	return extract(head, true), nil
}

// HookRuntimeEnv holds environment inputs shared by lifecycle hook handlers across harnesses.
type HookRuntimeEnv struct {
	LaunchMode    string
	LaunchName    string
	StateDir      string
	BrokerBaseURL string
	MuxMetadata   map[string]string
}

// HookRuntimeEnvFromEnv reads AGENTELEGRAPH_LAUNCH_*, mux metadata, harness state dir, and broker URL.
func HookRuntimeEnvFromEnv(h harness.Harness) HookRuntimeEnv {
	return HookRuntimeEnv{
		LaunchMode:    client.ReadNonEmptyEnv(client.EnvLaunchMode),
		LaunchName:    client.ReadNonEmptyEnv(client.EnvLaunchName),
		StateDir:      client.DefaultHarnessStateDir(h),
		BrokerBaseURL: ResolveBrokerBaseURLFromConfig(),
		MuxMetadata:   CollectMuxPaneMetadataFromEnv(),
	}
}

// ParsedLaunchMode parses LaunchMode into a canonical RegisterMode.
func (e HookRuntimeEnv) ParsedLaunchMode() (*core.RegisterMode, bool) {
	m, err := core.ParseRegisterMode(e.LaunchMode)
	if err != nil {
		return nil, false
	}
	return &m, true
}

// NormalizedLaunchMode returns the canonical wire label of LaunchMode when valid.
func (e HookRuntimeEnv) NormalizedLaunchMode() string {
	if m, ok := e.ParsedLaunchMode(); ok {
		return string(*m)
	}
	return ""
}

// NormalizedLaunchName returns trimmed LaunchName.
func (e HookRuntimeEnv) NormalizedLaunchName() string {
	s, _ := client.NonEmptyTrimmed(e.LaunchName)
	return s
}

// LoadCredential loads a cached SessionCredentialRecord keyed by nativeSessionID.
func (e HookRuntimeEnv) LoadCredential(nativeSessionID string) (*client.SessionCredentialRecord, bool) {
	if e.StateDir == "" {
		return nil, false
	}
	clean, ok := client.NonEmptyTrimmed(nativeSessionID)
	if !ok {
		return nil, false
	}
	return client.LoadCredentialInDir(e.StateDir, clean)
}

// PreRegisterHookRequest holds inputs for loopback HTTP session pre-registration from a hook.
type PreRegisterHookRequest struct {
	NativeSessionID string
	TranscriptPath  string
	SessionID       string
	Workspace       string
	Mode            *core.RegisterMode
}

// PreRegisterHookSession calls POST /sessions/register over loopback HTTP and persists 0o600 credentials.
func PreRegisterHookSession(
	ctx context.Context,
	h harness.Harness,
	env HookRuntimeEnv,
	req PreRegisterHookRequest,
) *broker.RegisterResponse {
	baseURL, ok := client.NonEmptyTrimmed(env.BrokerBaseURL)
	if !ok {
		return nil
	}
	sessionID, ok := client.NonEmptyTrimmed(req.SessionID)
	if !ok {
		return nil
	}
	workspace, ok := client.NonEmptyTrimmed(req.Workspace)
	if !ok {
		return nil
	}
	adapter, ok := harness.Lookup(h)
	if !ok {
		return nil
	}
	cleanNativeID, _ := client.NonEmptyTrimmed(req.NativeSessionID)

	var cachedSecret *string
	if cached, found := env.LoadCredential(cleanNativeID); found {
		if cid, ok := client.NonEmptyTrimmedPtr(cached.SessionID); ok && cid == sessionID {
			if sec, ok := client.NonEmptyTrimmedPtr(cached.SessionSecret); ok {
				cachedSecret = &sec
			}
		}
	}

	rawMeta := make(map[string]string, len(env.MuxMetadata)+1)
	maps.Copy(rawMeta, env.MuxMetadata)
	if tp, ok := client.NonEmptyTrimmed(req.TranscriptPath); ok {
		rawMeta["transcript_path"] = tp
	}
	metadata := SanitizeSafeMetadata(rawMeta)

	var convIDPtr *string
	if cid := NormalizeInjectableConversationID(req.NativeSessionID); cid != "" {
		convIDPtr = &cid
	}

	params := broker.RegisterParams{
		SessionID:      &sessionID,
		Vendor:         adapter.CanonicalVendorLabel,
		Workspace:      workspace,
		ConversationID: convIDPtr,
		Metadata:       metadata,
		SessionSecret:  cachedSecret,
		Mode:           req.Mode,
	}

	httpClient := client.FromBaseURL(baseURL, client.DefaultRegisterTimeout)
	resp, err := httpClient.RegisterSession(ctx, params)
	if err != nil || !resp.IsSuccess() || resp.Data == nil {
		return nil
	}
	reg := resp.Data.Data

	if env.StateDir != "" && cleanNativeID != "" {
		_, _ = client.SaveCredentialInDir(env.StateDir, h, cleanNativeID, client.CredentialUpdate{
			SessionID:     reg.Session.SessionID.String(),
			SessionSecret: reg.SessionSecret,
			Vendor:        adapter.CanonicalVendorLabel,
			Mode:          string(reg.Mode),
			Workspace:     workspace,
		}, NowUnixMs())
	}
	return &reg
}

// StandardPreToolUseInput holds normalized PreToolUse inputs shared across hook-capable harnesses.
type StandardPreToolUseInput struct {
	NativeSessionID string
	ToolName        string
	ToolInput       map[string]any
	Workspace       string
	TranscriptPath  string
}

// EvaluateStandardPreToolUse evaluates a PreToolUse hook payload across all six compact MCP tools.
func EvaluateStandardPreToolUse(
	h harness.Harness,
	env HookRuntimeEnv,
	input StandardPreToolUseInput,
	resolveNativeTitle func() (string, error),
) HookDecision {
	tool, ok := ParseMCPToolKind(input.ToolName)
	if !ok {
		return AllowDecision()
	}
	adapter, ok := harness.Lookup(h)
	if !ok {
		return AllowDecision()
	}
	baseInput := input.ToolInput
	if baseInput == nil {
		baseInput = map[string]any{}
	}
	cachedRecord, hasCached := env.LoadCredential(input.NativeSessionID)

	switch tool {
	case MCPToolSend, MCPToolRevoke, MCPToolAck, MCPToolQuery:
		var effectiveSID string
		if hasCached {
			effectiveSID, _ = client.NonEmptyTrimmedPtr(cachedRecord.SessionID)
		}
		if effectiveSID == "" && resolveNativeTitle != nil {
			if t, err := resolveNativeTitle(); err == nil {
				effectiveSID, _ = client.NonEmptyTrimmed(t)
			}
		}
		if effectiveSID == "" {
			effectiveSID = env.NormalizedLaunchName()
		}
		var cachedSecret string
		if hasCached && effectiveSID != "" {
			if cid, ok := client.NonEmptyTrimmedPtr(cachedRecord.SessionID); ok && cid == effectiveSID {
				cachedSecret, _ = client.NonEmptyTrimmedPtr(cachedRecord.SessionSecret)
			}
		}
		return applyPatchDecision(tool, baseInput, PreToolUsePatchContext{
			SessionID:     effectiveSID,
			SessionSecret: cachedSecret,
		})

	case MCPToolRegister, MCPToolWait:
		isRegister := tool == MCPToolRegister
		requested, _ := nonEmptyStringField(baseInput, "session_id")

		var nativeTitle string
		if resolveNativeTitle != nil {
			t, err := resolveNativeTitle()
			if err != nil {
				return DenyDecision(err.Error())
			}
			nativeTitle, _ = client.NonEmptyTrimmed(t)
		}

		var effectiveTitle string
		if nativeTitle != "" {
			if requested != "" && requested != nativeTitle {
				return ValidateSessionNameParity(requested, nativeTitle, adapter.RenameHint)
			}
			effectiveTitle = nativeTitle
		} else if isRegister || hasRegistrationMetadataMap(baseInput) {
			return ValidateSessionNameParity(requested, "", adapter.RenameHint)
		} else {
			if !hasCached {
				return AllowDecision()
			}
			cachedSID, ok := client.NonEmptyTrimmedPtr(cachedRecord.SessionID)
			if !ok {
				return AllowDecision()
			}
			if requested != "" && requested != cachedSID {
				return AllowDecision()
			}
			effectiveTitle = cachedSID
		}

		var cachedSecret string
		var cachedMode string
		if hasCached {
			if cid, ok := client.NonEmptyTrimmedPtr(cachedRecord.SessionID); ok && cid == effectiveTitle {
				cachedSecret, _ = client.NonEmptyTrimmedPtr(cachedRecord.SessionSecret)
				cachedMode, _ = client.NonEmptyTrimmedPtr(cachedRecord.Mode)
			}
		}
		launchMode, _ := client.NonEmptyTrimmed(env.LaunchMode)
		if launchMode == "" {
			launchMode = cachedMode
		}

		var meta map[string]string
		if isRegister {
			meta = env.MuxMetadata
		}
		return applyPatchDecision(tool, baseInput, PreToolUsePatchContext{
			SessionID:      effectiveTitle,
			SessionSecret:  cachedSecret,
			Vendor:         adapter.CanonicalVendorLabel,
			Workspace:      input.Workspace,
			Mode:           launchMode,
			ConversationID: input.NativeSessionID,
			TranscriptPath: input.TranscriptPath,
			Metadata:       meta,
		})
	default:
		return AllowDecision()
	}
}

func applyPatchDecision(tool MCPToolKind, baseInput map[string]any, ctx PreToolUsePatchContext) HookDecision {
	patch := ComputeToolInputPatch(tool, baseInput, ctx)
	if updated := ApplyToolInputPatch(baseInput, patch); updated != nil {
		return AllowWithUpdatedInputDecision(updated)
	}
	return AllowDecision()
}

func hasRegistrationMetadataMap(m map[string]any) bool {
	for _, key := range []string{"vendor", "workspace"} {
		if _, ok := nonEmptyStringField(m, key); ok {
			return true
		}
	}
	return false
}

// StandardPostRegisterInput holds normalized PostToolUse inputs for register or auto-registering wait.
type StandardPostRegisterInput struct {
	NativeSessionID string
	ToolName        string
	ToolInput       map[string]any
	ToolResponse    any
	Workspace       string
}

// StandardPostRegisterOutcome is the result of evaluating a PostToolUse register/wait payload.
type StandardPostRegisterOutcome struct {
	RegisteredSessionID string
	SystemMessage       string
}

// IntoSystemMessageJSON wraps SystemMessage into {"systemMessage": "..."} when non-empty.
func (o StandardPostRegisterOutcome) IntoSystemMessageJSON() map[string]any {
	if o.SystemMessage == "" {
		return nil
	}
	return map[string]any{"systemMessage": o.SystemMessage}
}

// EvaluateStandardPostRegister evaluates a PostToolUse payload for register or auto-registering wait.
func EvaluateStandardPostRegister(
	h harness.Harness,
	env HookRuntimeEnv,
	input StandardPostRegisterInput,
	fmtCfg *display.DisplayFormat,
	resolveFallbackTitle func() string,
) *StandardPostRegisterOutcome {
	if input.ToolName != "" && !IsRegisterToolName(input.ToolName) && !IsWaitToolName(input.ToolName) {
		return nil
	}
	adapter, ok := harness.Lookup(h)
	if !ok {
		return nil
	}
	envelope := UnwrapToolResponseJSONMatching(input.ToolResponse, func(m map[string]any) bool {
		_, hasSecret := nonEmptyStringField(m, "session_secret")
		return hasSecret
	})
	if envelope == nil {
		return nil
	}
	sessionSecret, ok := nonEmptyStringField(envelope, "session_secret")
	if !ok {
		return nil
	}
	existingCached, _ := env.LoadCredential(input.NativeSessionID)
	registeredID := resolveRegisteredSessionID(envelope, input.ToolInput, env, existingCached, resolveFallbackTitle)
	if registeredID == "" {
		return nil
	}

	var mode string
	for _, candidate := range []string{
		stringField(envelope, "mode"),
		stringField(input.ToolInput, "mode"),
		env.LaunchMode,
	} {
		if parsed, err := core.ParseRegisterMode(candidate); err == nil {
			mode = string(parsed)
			break
		}
	}
	if mode == "" && existingCached != nil {
		mode, _ = client.NonEmptyTrimmedPtr(existingCached.Mode)
	}

	workspace, _ := client.NonEmptyTrimmed(input.Workspace)
	if workspace == "" {
		if sess, ok := envelope["session"].(map[string]any); ok {
			workspace, _ = nonEmptyStringField(sess, "workspace")
		}
	}
	if workspace == "" {
		workspace, _ = nonEmptyStringField(input.ToolInput, "workspace")
	}

	_, hasSessionObj := envelope["session"]
	isWait := IsWaitToolName(input.ToolName)
	isRegister := IsRegisterToolName(input.ToolName) || (!isWait && hasSessionObj)

	shouldPersist := true
	if (isWait || !isRegister) && existingCached != nil {
		if existingSID, ok := client.NonEmptyTrimmedPtr(existingCached.SessionID); ok && existingSID != registeredID {
			shouldPersist = false
		}
	}

	if shouldPersist && env.StateDir != "" {
		if nativeID, ok := client.NonEmptyTrimmed(input.NativeSessionID); ok {
			_, _ = client.SaveCredentialInDir(env.StateDir, h, nativeID, client.CredentialUpdate{
				SessionID:     registeredID,
				SessionSecret: sessionSecret,
				Vendor:        adapter.CanonicalVendorLabel,
				Mode:          mode,
				Workspace:     workspace,
			}, NowUnixMs())
		}
	}

	echoRendered, hasEcho := envelope["echo_rendered"].(bool)

	var parts []string
	if isRegister && hasEcho && !echoRendered {
		style := display.DefaultDisplayFormat()
		if fmtCfg != nil {
			style = *fmtCfg
		}
		if card := display.FormatToolResultCard("register", envelope, style, display.PlainTarget(), 0); card != nil && *card != "" {
			parts = append(parts, *card)
		}
	}

	if unreadCount := jsonUint64(envelope, "unread_count"); unreadCount > 0 {
		noun := "messages"
		if unreadCount == 1 {
			noun = "message"
		}
		parts = append(parts, fmt.Sprintf(
			"agentelegraph: %d unread %s waiting for %q — call `wait(timeout_seconds: 0)` to drain.",
			unreadCount, noun, registeredID,
		))
	}

	return &StandardPostRegisterOutcome{
		RegisteredSessionID: registeredID,
		SystemMessage:       strings.Join(parts, "\n"),
	}
}

func stringField(m map[string]any, key string) string {
	if m == nil {
		return ""
	}
	s, _ := nonEmptyStringField(m, key)
	return s
}

func jsonUint64(m map[string]any, key string) uint64 {
	raw, ok := m[key]
	if !ok || raw == nil {
		return 0
	}
	switch v := raw.(type) {
	case float64:
		if v > 0 {
			return uint64(v)
		}
	case int64:
		if v > 0 {
			return uint64(v)
		}
	case int:
		if v > 0 {
			return uint64(v)
		}
	}
	return 0
}

func resolveRegisteredSessionID(
	envelope map[string]any,
	toolInput map[string]any,
	env HookRuntimeEnv,
	existingCached *client.SessionCredentialRecord,
	resolveFallbackTitle func() string,
) string {
	if sess, ok := envelope["session"].(map[string]any); ok {
		if id, ok := nonEmptyStringField(sess, "session_id"); ok {
			return id
		}
	}
	if id, ok := nonEmptyStringField(envelope, "session_id"); ok {
		return id
	}
	if id, ok := nonEmptyStringField(toolInput, "session_id"); ok {
		return id
	}
	if msgs, ok := envelope["messages"].([]any); ok && len(msgs) > 0 {
		if first, ok := msgs[0].(map[string]any); ok {
			if id, ok := nonEmptyStringField(first, "to_session"); ok {
				return id
			}
		}
	}
	if resolveFallbackTitle != nil {
		if t, ok := client.NonEmptyTrimmed(resolveFallbackTitle()); ok {
			return t
		}
	}
	if existingCached != nil {
		if id, ok := client.NonEmptyTrimmedPtr(existingCached.SessionID); ok {
			return id
		}
	}
	return env.NormalizedLaunchName()
}
