// Package proxy implements the zero-LLM stdio-to-Streamable-HTTP MCP reconnect
// proxy (`agentelegraph mcp-proxy`).
package proxy

import (
	"encoding/json"
	"fmt"
	"maps"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/hooks"
	"github.com/nhooey/agentelegraph/internal/version"
)

const (
	// MaxReconnectAttempts bounds reconnect/retry attempts per request or SSE episode.
	MaxReconnectAttempts uint32 = 8

	// DefaultProtocolVersion is the fallback MCP protocol version when initialize omits it.
	DefaultProtocolVersion = "2025-03-26"
)

// ProxyClientVersion is reported in default clientInfo if downstream initialize omits it.
var ProxyClientVersion = version.Version

// ProxyRetryPolicy holds reconnect timeout and bounded exponential backoff parameters.
type ProxyRetryPolicy struct {
	ReconnectTimeout time.Duration
	InitialBackoff   time.Duration
	MaxBackoff       time.Duration
}

// RetryPolicyFromConfig builds a ProxyRetryPolicy from validated ProxyConfig.
func RetryPolicyFromConfig(cfg config.ProxyConfig) ProxyRetryPolicy {
	return ProxyRetryPolicy{
		ReconnectTimeout: time.Duration(cfg.ReconnectTimeoutSeconds) * time.Second,
		InitialBackoff:   time.Duration(cfg.InitialBackoffMs) * time.Millisecond,
		MaxBackoff:       time.Duration(cfg.MaxBackoffMs) * time.Millisecond,
	}
}

// BackoffForAttempt computes bounded exponential backoff (InitialBackoff * 2^attempt, capped at MaxBackoff).
func (p ProxyRetryPolicy) BackoffForAttempt(attempt uint32) time.Duration {
	shift := min(attempt, 30)
	factor := time.Duration(1 << shift)
	if p.InitialBackoff <= 0 {
		return 0
	}
	// Guard against int64 duration overflow.
	if p.InitialBackoff > time.Duration(1<<62)/factor {
		return p.MaxBackoff
	}
	d := p.InitialBackoff * factor
	if p.MaxBackoff > 0 && d > p.MaxBackoff {
		return p.MaxBackoff
	}
	return d
}

// ToolRetryPolicy classifies the safe idempotency retry boundary for an upstream MCP request.
type ToolRetryPolicy int

const (
	// ToolRetryAlways is safe to retry across broker restarts, mid-flight disconnects, and HTTP 404/502/503.
	ToolRetryAlways ToolRetryPolicy = iota
	// ToolRetryPreSendOnly is safe to retry only when TCP connect failed before bytes were sent.
	ToolRetryPreSendOnly
	// ToolRetryNever never automatically retries.
	ToolRetryNever
)

// ClassifyToolRetryPolicy classifies the safe retry boundary for an MCP tools/call tool name.
func ClassifyToolRetryPolicy(toolName string) ToolRetryPolicy {
	switch toolName {
	case "wait", "register", "query", "revoke":
		return ToolRetryAlways
	case "send", "ack":
		return ToolRetryPreSendOnly
	default:
		return ToolRetryNever
	}
}

// ClassifyToolCallRetryPolicy upgrades single-recipient send calls carrying a valid
// idempotency_key (and no to_filter) to ToolRetryAlways.
func ClassifyToolCallRetryPolicy(toolName string, arguments map[string]any) ToolRetryPolicy {
	if toolName == "send" && isIdempotentSingleRecipientSend(arguments) {
		return ToolRetryAlways
	}
	return ClassifyToolRetryPolicy(toolName)
}

func isIdempotentSingleRecipientSend(args map[string]any) bool {
	if args == nil {
		return false
	}
	rawKey, ok := args["idempotency_key"].(string)
	if !ok {
		return false
	}
	if _, err := core.ParseIdempotencyKey(rawKey); err != nil {
		return false
	}
	toSess, ok := args["to_session"].(string)
	if !ok || strings.TrimSpace(toSess) == "" {
		return false
	}
	if filter, exists := args["to_filter"]; exists && filter != nil {
		return false
	}
	return true
}

// ClassifyMethodRetryPolicy classifies the safe retry boundary for any downstream JSON-RPC method.
func ClassifyMethodRetryPolicy(method string, params map[string]any) ToolRetryPolicy {
	switch method {
	case "tools/call":
		if params == nil {
			return ToolRetryNever
		}
		name, ok := params["name"].(string)
		if !ok || name == "" {
			return ToolRetryNever
		}
		args, _ := params["arguments"].(map[string]any)
		return ClassifyToolCallRetryPolicy(name, args)
	case "initialize", "tools/list", "ping", "resources/list", "prompts/list":
		return ToolRetryAlways
	default:
		return ToolRetryNever
	}
}

// IsWaitTool reports whether toolName is "wait".
func IsWaitTool(toolName string) bool { return toolName == "wait" }

// IsRegisterTool reports whether toolName is "register".
func IsRegisterTool(toolName string) bool { return toolName == "register" }

// UpstreamFailureKind classifies upstream transport/HTTP failures.
type UpstreamFailureKind int

const (
	FailurePreConnect UpstreamFailureKind = iota
	FailureMidFlightDisconnect
	FailureHTTPStatus
	FailureTimeout
	FailureProtocol
)

// UpstreamFailure represents a categorized upstream transport or HTTP failure.
type UpstreamFailure struct {
	Kind        UpstreamFailureKind
	StatusCode  int
	BodyPreview string
	Message     string
}

func (f *UpstreamFailure) Error() string {
	return f.DisplayMessage()
}

// IsRetryable reports whether this failure may be retried transparently under policy.
func (f *UpstreamFailure) IsRetryable(policy ToolRetryPolicy) bool {
	if f == nil {
		return false
	}
	switch policy {
	case ToolRetryAlways:
		switch f.Kind {
		case FailurePreConnect, FailureMidFlightDisconnect, FailureTimeout:
			return true
		case FailureHTTPStatus:
			return f.StatusCode == 404 || f.StatusCode == 502 || f.StatusCode == 503
		default:
			return false
		}
	case ToolRetryPreSendOnly:
		return f.Kind == FailurePreConnect
	default:
		return false
	}
}

// IndicatesRestart reports whether this failure indicates the broker restarted or lost the MCP session.
func (f *UpstreamFailure) IndicatesRestart() bool {
	if f == nil {
		return false
	}
	switch f.Kind {
	case FailurePreConnect, FailureMidFlightDisconnect:
		return true
	case FailureHTTPStatus:
		return f.StatusCode == 404 || f.StatusCode == 502 || f.StatusCode == 503
	default:
		return false
	}
}

// IsPermanentClientError reports whether this failure is a permanent HTTP 4xx client error
// (excluding 404 session-not-found, 408 timeout, and 429 rate-limit).
func (f *UpstreamFailure) IsPermanentClientError() bool {
	if f == nil || f.Kind != FailureHTTPStatus {
		return false
	}
	return f.StatusCode >= 400 && f.StatusCode < 500 &&
		f.StatusCode != 404 && f.StatusCode != 408 && f.StatusCode != 429
}

// DisplayMessage formats a concise human-readable error message for downstream JSON-RPC errors.
func (f *UpstreamFailure) DisplayMessage() string {
	if f == nil {
		return ""
	}
	switch f.Kind {
	case FailurePreConnect:
		return "broker unreachable before send: " + f.Message
	case FailureMidFlightDisconnect:
		return "broker disconnected mid-flight: " + f.Message
	case FailureHTTPStatus:
		if f.BodyPreview == "" {
			return fmt.Sprintf("broker returned HTTP %d", f.StatusCode)
		}
		return fmt.Sprintf("broker returned HTTP %d: %s", f.StatusCode, f.BodyPreview)
	case FailureTimeout:
		return "broker request timed out: " + f.Message
	case FailureProtocol:
		return "invalid broker MCP response: " + f.Message
	default:
		return f.Message
	}
}

// WaitResponseDisposition classifies an upstream wait tools/call result.
type WaitResponseDisposition int

const (
	// WaitForwardDownstream forwards the wait result directly to the downstream client.
	WaitForwardDownstream WaitResponseDisposition = iota
	// WaitBrokerRestarting suppresses broker_restarting: true with empty messages and recovers silently.
	WaitBrokerRestarting
)

// UnwrapToolCallResult extracts the structured JSON object from an MCP tools/call result
// (checking structuredContent first, then content[].text JSON).
func UnwrapToolCallResult(result map[string]any) (map[string]any, error) {
	if result == nil {
		return nil, fmt.Errorf("nil tool result")
	}
	if isErr, ok := result["isError"].(bool); ok && isErr {
		if items, ok := result["content"].([]any); ok {
			for _, item := range items {
				if obj, ok := item.(map[string]any); ok {
					if text, ok := obj["text"].(string); ok && strings.TrimSpace(text) != "" {
						return nil, fmt.Errorf("%s", strings.TrimSpace(text))
					}
				}
			}
		}
		return nil, fmt.Errorf("tool returned isError=true")
	}
	if sc, ok := result["structuredContent"].(map[string]any); ok {
		return sc, nil
	}
	if items, ok := result["content"].([]any); ok {
		for _, item := range items {
			obj, ok := item.(map[string]any)
			if !ok {
				continue
			}
			if typ, _ := obj["type"].(string); typ != "" && typ != "text" {
				continue
			}
			text, ok := obj["text"].(string)
			if !ok || strings.TrimSpace(text) == "" {
				continue
			}
			var parsed map[string]any
			if err := json.Unmarshal([]byte(text), &parsed); err == nil && parsed != nil {
				return parsed, nil
			}
		}
	}
	return nil, fmt.Errorf("tool result contained neither structuredContent nor JSON text content")
}

// ClassifyWaitToolResult classifies a tools/call JSON-RPC "result" object for wait.
func ClassifyWaitToolResult(result map[string]any) WaitResponseDisposition {
	payload, err := UnwrapToolCallResult(result)
	if err != nil {
		return WaitForwardDownstream
	}
	restarting, _ := payload["broker_restarting"].(bool)
	msgs, _ := payload["messages"].([]any)
	if restarting && len(msgs) == 0 {
		return WaitBrokerRestarting
	}
	return WaitForwardDownstream
}

// RemainingWaitTimeoutSeconds deducts elapsed wall-clock time from a finite positive wait
// timeout when resuming after a broker restart, clamping to 0 for a final atomic drain.
func RemainingWaitTimeoutSeconds(original *int64, elapsed time.Duration) *int64 {
	if original == nil {
		return nil
	}
	t := *original
	if t <= 0 {
		cp := t
		return &cp
	}
	elapsedSecs := int64(elapsed / time.Second)
	rem := max(t-elapsedSecs, 0)
	return &rem
}

// DownstreamInitState captures downstream MCP initialize parameters for upstream re-initialization.
type DownstreamInitState struct {
	ProtocolVersion         string
	Capabilities            map[string]any
	ClientInfo              map[string]any
	AdvertisesClaudeChannel bool
}

// DownstreamInitStateFromParams captures downstream initialize params and detects claude/channel.
func DownstreamInitStateFromParams(params map[string]any) DownstreamInitState {
	var protoVer string
	var caps map[string]any
	var clientInfo map[string]any

	if params != nil {
		if pv, ok := params["protocolVersion"].(string); ok && strings.TrimSpace(pv) != "" {
			protoVer = pv
		}
		if c, ok := params["capabilities"].(map[string]any); ok {
			caps = cloneMap(c)
		}
		if ci, ok := params["clientInfo"].(map[string]any); ok {
			clientInfo = cloneMap(ci)
		}
	}
	if caps == nil {
		caps = map[string]any{}
	}
	if clientInfo == nil {
		clientInfo = map[string]any{
			"name":    "agentelegraph-mcp-proxy",
			"version": ProxyClientVersion,
		}
	}

	advertises := false
	if exp, ok := caps["experimental"].(map[string]any); ok {
		if val, exists := exp["claude/channel"]; exists && val != nil {
			advertises = true
		}
	}

	return DownstreamInitState{
		ProtocolVersion:         protoVer,
		Capabilities:            caps,
		ClientInfo:              clientInfo,
		AdvertisesClaudeChannel: advertises,
	}
}

// ToInitializeParams builds upstream initialize params preserving downstream capabilities and clientInfo.
func (s DownstreamInitState) ToInitializeParams() map[string]any {
	pv := s.ProtocolVersion
	if pv == "" {
		pv = DefaultProtocolVersion
	}
	caps := s.Capabilities
	if caps == nil {
		caps = map[string]any{}
	}
	ci := s.ClientInfo
	if ci == nil {
		ci = map[string]any{
			"name":    "agentelegraph-mcp-proxy",
			"version": ProxyClientVersion,
		}
	}
	return map[string]any{
		"protocolVersion": pv,
		"capabilities":    caps,
		"clientInfo":      ci,
	}
}

// SessionIdentity holds cached broker session identity observed by the proxy for transparent
// re-binding and re-registration across broker restarts.
type SessionIdentity struct {
	SessionID             string
	Vendor                string
	Workspace             string
	Description           string
	Mode                  string
	ConversationID        string
	Metadata              map[string]string
	SupportsClaudeChannel *bool
	SessionSecret         string
}

func updateStrFromMap(slot *string, m map[string]any, key string) {
	if m == nil {
		return
	}
	if raw, ok := m[key].(string); ok {
		if clean, ok := client.NonEmptyTrimmed(raw); ok {
			*slot = clean
		}
	}
}

func extractStringMap(m map[string]any, key string) (map[string]string, bool) {
	if m == nil {
		return nil, false
	}
	raw, exists := m[key]
	if !exists || raw == nil {
		return nil, false
	}
	switch typed := raw.(type) {
	case map[string]string:
		if len(typed) == 0 {
			return nil, false
		}
		out := make(map[string]string, len(typed))
		maps.Copy(out, typed)
		return out, true
	case map[string]any:
		if len(typed) == 0 {
			return nil, false
		}
		out := make(map[string]string, len(typed))
		for k, v := range typed {
			if s, ok := v.(string); ok {
				out[k] = s
			}
		}
		if len(out) == 0 {
			return nil, false
		}
		return out, true
	default:
		return nil, false
	}
}

func (id *SessionIdentity) mergeMetadata(incoming map[string]string) {
	if len(incoming) == 0 {
		return
	}
	if id.Metadata == nil {
		id.Metadata = make(map[string]string, len(incoming))
	}
	maps.Copy(id.Metadata, incoming)
}

// ObserveRegisterRequest captures fields from an outgoing register tool call.
func (id *SessionIdentity) ObserveRegisterRequest(args map[string]any) {
	updateStrFromMap(&id.SessionID, args, "session_id")
	updateStrFromMap(&id.Vendor, args, "vendor")
	updateStrFromMap(&id.Workspace, args, "workspace")
	updateStrFromMap(&id.Description, args, "description")
	updateStrFromMap(&id.Mode, args, "mode")
	updateStrFromMap(&id.ConversationID, args, "conversation_id")
	if meta, ok := extractStringMap(args, "metadata"); ok {
		id.mergeMetadata(meta)
	}
	updateStrFromMap(&id.SessionSecret, args, "session_secret")
	if flag, ok := args["supports_claude_channel"].(bool); ok {
		cp := flag
		id.SupportsClaudeChannel = &cp
	}
}

// ObserveRegisterResponse captures canonical session identity and session_secret from register result.
func (id *SessionIdentity) ObserveRegisterResponse(toolResult map[string]any) {
	payload, err := UnwrapToolCallResult(toolResult)
	if err != nil {
		return
	}
	if sess, ok := payload["session"].(map[string]any); ok {
		updateStrFromMap(&id.SessionID, sess, "session_id")
		updateStrFromMap(&id.Vendor, sess, "vendor")
		updateStrFromMap(&id.Workspace, sess, "workspace")
		updateStrFromMap(&id.Description, sess, "description")
		updateStrFromMap(&id.ConversationID, sess, "conversation_id")
		if meta, ok := extractStringMap(sess, "metadata"); ok {
			id.Metadata = meta
		}
		if flag, ok := sess["supports_claude_channel"].(bool); ok {
			cp := flag
			id.SupportsClaudeChannel = &cp
		}
	}
	updateStrFromMap(&id.Mode, payload, "mode")
	updateStrFromMap(&id.SessionSecret, payload, "session_secret")
}

// ObserveWaitRequest captures fields from an outgoing wait tool call.
func (id *SessionIdentity) ObserveWaitRequest(args map[string]any) {
	updateStrFromMap(&id.SessionID, args, "session_id")
	updateStrFromMap(&id.SessionSecret, args, "session_secret")
	updateStrFromMap(&id.Vendor, args, "vendor")
	updateStrFromMap(&id.Workspace, args, "workspace")
	updateStrFromMap(&id.Description, args, "description")
	updateStrFromMap(&id.Mode, args, "mode")
}

// ObserveWaitResponse captures session_secret returned by an auto-registering wait call.
func (id *SessionIdentity) ObserveWaitResponse(toolResult map[string]any) {
	payload, err := UnwrapToolCallResult(toolResult)
	if err != nil {
		return
	}
	updateStrFromMap(&id.SessionSecret, payload, "session_secret")
}

// ObserveSenderRequest captures from_session and session_secret from send/revoke.
func (id *SessionIdentity) ObserveSenderRequest(args map[string]any) {
	updateStrFromMap(&id.SessionID, args, "from_session")
	updateStrFromMap(&id.SessionSecret, args, "session_secret")
}

// ObserveAckRequest captures session_id and session_secret from ack.
func (id *SessionIdentity) ObserveAckRequest(args map[string]any) {
	updateStrFromMap(&id.SessionID, args, "session_id")
	updateStrFromMap(&id.SessionSecret, args, "session_secret")
}

// ObserveQueryRequest captures caller_session and session_secret from query.
func (id *SessionIdentity) ObserveQueryRequest(args map[string]any) {
	updateStrFromMap(&id.SessionID, args, "caller_session")
	updateStrFromMap(&id.SessionSecret, args, "session_secret")
}

// MergeCachedCredentials merges cached credentials without overwriting live credentials.
func (id *SessionIdentity) MergeCachedCredentials(sessionID, sessionSecret string) {
	if id.SessionID == "" {
		if clean, ok := client.NonEmptyTrimmed(sessionID); ok {
			id.SessionID = clean
		}
	}
	if id.SessionSecret == "" {
		if clean, ok := client.NonEmptyTrimmed(sessionSecret); ok {
			id.SessionSecret = clean
		}
	}
}

// MergeCredentialRecord merges a SessionCredentialRecord without overwriting live fields.
func (id *SessionIdentity) MergeCredentialRecord(rec *client.SessionCredentialRecord) {
	if rec == nil {
		return
	}
	sid, _ := client.NonEmptyTrimmedPtr(rec.SessionID)
	sec, _ := client.NonEmptyTrimmedPtr(rec.SessionSecret)
	id.MergeCachedCredentials(sid, sec)
	if id.Vendor == "" {
		if v, ok := client.NonEmptyTrimmedPtr(rec.Vendor); ok {
			id.Vendor = v
		}
	}
	if id.Workspace == "" {
		if ws, ok := client.NonEmptyTrimmedPtr(rec.Workspace); ok {
			id.Workspace = ws
		}
	}
	if id.Mode == "" {
		if m, ok := client.NonEmptyTrimmedPtr(rec.Mode); ok {
			id.Mode = m
		}
	}
}

// ObserveQuerySessionResponse captures session metadata for id.SessionID from a query sessions response.
func (id *SessionIdentity) ObserveQuerySessionResponse(toolResult map[string]any) {
	if id.SessionID == "" {
		return
	}
	payload, err := UnwrapToolCallResult(toolResult)
	if err != nil {
		return
	}
	items, ok := payload["items"].([]any)
	if !ok {
		return
	}
	for _, raw := range items {
		entry, ok := raw.(map[string]any)
		if !ok {
			continue
		}
		if sid, _ := entry["session_id"].(string); sid != id.SessionID {
			continue
		}
		if id.Vendor == "" {
			updateStrFromMap(&id.Vendor, entry, "vendor")
		}
		if id.Workspace == "" {
			updateStrFromMap(&id.Workspace, entry, "workspace")
		}
		if id.Description == "" {
			updateStrFromMap(&id.Description, entry, "description")
		}
		if id.Mode == "" {
			updateStrFromMap(&id.Mode, entry, "mode")
		}
		if id.ConversationID == "" {
			updateStrFromMap(&id.ConversationID, entry, "conversation_id")
		}
		if len(id.Metadata) == 0 {
			if meta, ok := extractStringMap(entry, "metadata"); ok {
				id.Metadata = meta
			}
		}
		if id.SupportsClaudeChannel == nil {
			if flag, ok := entry["supports_claude_channel"].(bool); ok {
				cp := flag
				id.SupportsClaudeChannel = &cp
			}
		}
		return
	}
}

// ApplyToolCredentials injects cached caller identity and session_secret across all six MCP tools,
// strictly guarded by exact session_id ownership, and deducts elapsedForWait from finite wait timeouts.
func (id *SessionIdentity) ApplyToolCredentials(
	toolName string,
	originalArgs map[string]any,
	fallback *client.SessionCredentialRecord,
	elapsedForWait *time.Duration,
) map[string]any {
	out := cloneMap(originalArgs)
	tool, ok := hooks.ParseMCPToolKind(toolName)
	if !ok {
		return out
	}

	if tool == hooks.MCPToolWait && elapsedForWait != nil {
		if rawTimeout, exists := out["timeout_seconds"]; exists {
			if orig, ok := asInt64(rawTimeout); ok {
				if adj := RemainingWaitTimeoutSeconds(&orig, *elapsedForWait); adj != nil {
					out["timeout_seconds"] = *adj
				}
			}
		}
	}

	explicitTarget := ExtractExplicitToolSession(toolName, originalArgs)

	var matchingFallback *client.SessionCredentialRecord
	if fallback != nil {
		if recSID, ok := client.NonEmptyTrimmedPtr(fallback.SessionID); ok {
			switch {
			case id.SessionID != "":
				if id.SessionID == recSID {
					matchingFallback = fallback
				}
			case explicitTarget != "":
				if explicitTarget == recSID {
					matchingFallback = fallback
				}
			default:
				matchingFallback = fallback
			}
		}
	}

	effSID := id.SessionID
	if effSID == "" && matchingFallback != nil {
		effSID, _ = client.NonEmptyTrimmedPtr(matchingFallback.SessionID)
	}

	// Exact session_id ownership guard: never inject credentials or defaults for a different session.
	if explicitTarget != "" && effSID != "" && explicitTarget != effSID {
		return out
	}

	effSecret := id.SessionSecret
	if effSecret == "" && matchingFallback != nil {
		effSecret, _ = client.NonEmptyTrimmedPtr(matchingFallback.SessionSecret)
	}
	effVendor := id.Vendor
	if effVendor == "" && matchingFallback != nil {
		effVendor, _ = client.NonEmptyTrimmedPtr(matchingFallback.Vendor)
	}
	effWorkspace := id.Workspace
	if effWorkspace == "" && matchingFallback != nil {
		effWorkspace, _ = client.NonEmptyTrimmedPtr(matchingFallback.Workspace)
	}
	effMode := id.Mode
	if effMode == "" && matchingFallback != nil {
		effMode, _ = client.NonEmptyTrimmedPtr(matchingFallback.Mode)
	}

	patchCtx := hooks.PreToolUsePatchContext{
		SessionID:     effSID,
		SessionSecret: effSecret,
		Vendor:        effVendor,
		Workspace:     effWorkspace,
		Mode:          effMode,
	}
	patch := hooks.ComputeToolInputPatch(tool, out, patchCtx)
	if patched := hooks.ApplyToolInputPatch(out, patch); patched != nil {
		out = patched
	}

	if tool == hooks.MCPToolWait && elapsedForWait != nil && id.Description != "" {
		if existing, ok := out["description"].(string); !ok || strings.TrimSpace(existing) == "" {
			out["description"] = id.Description
		}
	}

	return out
}

// RebindRegisterArguments builds register tool arguments for re-binding after a broker restart.
// Returns nil when vendor and workspace have not been observed yet.
func (id *SessionIdentity) RebindRegisterArguments() map[string]any {
	if id.Vendor == "" || id.Workspace == "" {
		return nil
	}
	m := map[string]any{
		"vendor":    id.Vendor,
		"workspace": id.Workspace,
	}
	if id.SessionID != "" {
		m["session_id"] = id.SessionID
	}
	if id.Description != "" {
		m["description"] = id.Description
	}
	if id.Mode != "" {
		m["mode"] = id.Mode
	}
	if id.ConversationID != "" {
		m["conversation_id"] = id.ConversationID
	}
	if len(id.Metadata) > 0 {
		metaCopy := make(map[string]string, len(id.Metadata))
		maps.Copy(metaCopy, id.Metadata)
		m["metadata"] = metaCopy
	}
	if id.SupportsClaudeChannel != nil {
		m["supports_claude_channel"] = *id.SupportsClaudeChannel
	}
	if id.SessionSecret != "" {
		m["session_secret"] = id.SessionSecret
	}
	return m
}

// InFlightKey uniquely identifies an active downstream JSON-RPC request instance.
type InFlightKey struct {
	DownstreamKey string
	InstanceID    uint64
}

// InFlightRequest tracks an active downstream JSON-RPC request.
type InFlightRequest struct {
	DownstreamID any
	UpstreamID   uint64
	Method       string
	ToolName     string
}

// ProxyState holds the complete pure state tracked by a single mcp-proxy instance.
type ProxyState struct {
	Init                 *DownstreamInitState
	UpstreamMCPSessionID string
	Identity             SessionIdentity
	InFlight             map[InFlightKey]*InFlightRequest
}

// NewProxyState initializes an empty ProxyState.
func NewProxyState() ProxyState {
	return ProxyState{
		InFlight: make(map[InFlightKey]*InFlightRequest),
	}
}

// CanonicalRequestKey produces a stable string key for a JSON-RPC request id.
func CanonicalRequestKey(id any) string {
	switch v := id.(type) {
	case string:
		return "s:" + v
	case float64:
		if float64(int64(v)) == v {
			return fmt.Sprintf("n:%d", int64(v))
		}
		return fmt.Sprintf("n:%g", v)
	case int:
		return fmt.Sprintf("n:%d", v)
	case int64:
		return fmt.Sprintf("n:%d", v)
	case uint64:
		return fmt.Sprintf("n:%d", v)
	case json.Number:
		return "n:" + v.String()
	default:
		b, _ := json.Marshal(v)
		return "o:" + string(b)
	}
}

// ExtractExplicitToolSession extracts the explicit caller target session named in args for toolName.
func ExtractExplicitToolSession(toolName string, args map[string]any) string {
	if args == nil {
		return ""
	}
	tool, ok := hooks.ParseMCPToolKind(toolName)
	if !ok {
		return ""
	}
	getStr := func(key string) string {
		s, _ := args[key].(string)
		clean, _ := client.NonEmptyTrimmed(s)
		return clean
	}
	switch tool {
	case hooks.MCPToolRegister, hooks.MCPToolWait, hooks.MCPToolAck:
		return getStr("session_id")
	case hooks.MCPToolSend, hooks.MCPToolRevoke:
		return getStr("from_session")
	case hooks.MCPToolQuery:
		if cs := getStr("caller_session"); cs != "" {
			return cs
		}
		if sid := getStr("session_id"); sid != "" && !strings.ContainsAny(sid, "*?") {
			return sid
		}
		return ""
	default:
		return ""
	}
}

// ToolArgsHaveSessionSecret reports whether args already carries a non-empty session_secret.
func ToolArgsHaveSessionSecret(args map[string]any) bool {
	if args == nil {
		return false
	}
	s, ok := args["session_secret"].(string)
	return ok && strings.TrimSpace(s) != ""
}

// ShouldRunSSE reports whether the proxy should maintain a GET /mcp SSE relay.
func (s *ProxyState) ShouldRunSSE() bool {
	if s.Init != nil && s.Init.AdvertisesClaudeChannel {
		return true
	}
	return s.Identity.SupportsClaudeChannel != nil && *s.Identity.SupportsClaudeChannel
}

// ObserveInitialize records downstream initialize parameters.
func (s *ProxyState) ObserveInitialize(params map[string]any) {
	init := DownstreamInitStateFromParams(params)
	s.Init = &init
}

// ObserveToolCallRequest updates cached session identity from an outgoing tools/call request.
func (s *ProxyState) ObserveToolCallRequest(toolName string, args map[string]any) {
	switch toolName {
	case "register":
		s.Identity.ObserveRegisterRequest(args)
	case "wait":
		s.Identity.ObserveWaitRequest(args)
	case "send", "revoke":
		s.Identity.ObserveSenderRequest(args)
	case "ack":
		s.Identity.ObserveAckRequest(args)
	case "query":
		s.Identity.ObserveQueryRequest(args)
	}
}

// ObserveToolCallResponse updates cached session identity from a completed tools/call response.
func (s *ProxyState) ObserveToolCallResponse(toolName string, toolResult map[string]any) {
	if IsRegisterTool(toolName) {
		s.Identity.ObserveRegisterResponse(toolResult)
	} else if IsWaitTool(toolName) {
		s.Identity.ObserveWaitResponse(toolResult)
	}
}

// TrackInFlight registers an active downstream request and returns its unique InFlightKey.
func (s *ProxyState) TrackInFlight(downstreamID any, upstreamID uint64, method, toolName string) InFlightKey {
	if s.InFlight == nil {
		s.InFlight = make(map[InFlightKey]*InFlightRequest)
	}
	key := InFlightKey{
		DownstreamKey: CanonicalRequestKey(downstreamID),
		InstanceID:    upstreamID,
	}
	s.InFlight[key] = &InFlightRequest{
		DownstreamID: downstreamID,
		UpstreamID:   upstreamID,
		Method:       method,
		ToolName:     toolName,
	}
	return key
}

// UpdateUpstreamID updates the upstream JSON-RPC ID for a tracked request on retry.
func (s *ProxyState) UpdateUpstreamID(key InFlightKey, upstreamID uint64) {
	if req, ok := s.InFlight[key]; ok {
		req.UpstreamID = upstreamID
	}
}

// RemoveInFlight removes a tracked in-flight request.
func (s *ProxyState) RemoveInFlight(key InFlightKey) {
	delete(s.InFlight, key)
}

// LookupInFlightUpstreamIDs returns all tracked upstream IDs matching downstreamID.
func (s *ProxyState) LookupInFlightUpstreamIDs(downstreamID any) []uint64 {
	target := CanonicalRequestKey(downstreamID)
	var out []uint64
	for k, req := range s.InFlight {
		if k.DownstreamKey == target {
			out = append(out, req.UpstreamID)
		}
	}
	return out
}

// InFlightUpstreamIDs returns all currently tracked upstream JSON-RPC request IDs.
func (s *ProxyState) InFlightUpstreamIDs() []uint64 {
	out := make([]uint64, 0, len(s.InFlight))
	for _, req := range s.InFlight {
		out = append(out, req.UpstreamID)
	}
	return out
}

func cloneMap(in map[string]any) map[string]any {
	if in == nil {
		return map[string]any{}
	}
	out := make(map[string]any, len(in))
	maps.Copy(out, in)
	return out
}

func asInt64(v any) (int64, bool) {
	switch n := v.(type) {
	case int64:
		return n, true
	case int:
		return int64(n), true
	case float64:
		return int64(n), true
	case json.Number:
		parsed, err := n.Int64()
		return parsed, err == nil
	default:
		return 0, false
	}
}
