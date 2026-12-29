package hooks

import (
	"maps"
	"strings"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
)

// MCPToolKind classifies the six compact agentelegraph MCP tools.
type MCPToolKind string

const (
	MCPToolRegister MCPToolKind = "register"
	MCPToolWait     MCPToolKind = "wait"
	MCPToolSend     MCPToolKind = "send"
	MCPToolRevoke   MCPToolKind = "revoke"
	MCPToolAck      MCPToolKind = "ack"
	MCPToolQuery    MCPToolKind = "query"
)

var allMCPTools = []MCPToolKind{
	MCPToolRegister,
	MCPToolWait,
	MCPToolSend,
	MCPToolRevoke,
	MCPToolAck,
	MCPToolQuery,
}

// IdentityField returns the JSON argument key carrying the caller's session identity.
func (k MCPToolKind) IdentityField() string {
	switch k {
	case MCPToolRegister, MCPToolWait, MCPToolAck:
		return "session_id"
	case MCPToolSend, MCPToolRevoke:
		return "from_session"
	case MCPToolQuery:
		return "caller_session"
	default:
		return "session_id"
	}
}

// ParseMCPToolKind classifies a hook tool_name into one of the six compact MCP tools.
func ParseMCPToolKind(toolName string) (MCPToolKind, bool) {
	for _, kind := range allMCPTools {
		if MatchesMCPToolName(toolName, string(kind)) {
			return kind, true
		}
	}
	return "", false
}

// PreToolUsePatchContext holds pure resolved context inputs for ComputeToolInputPatch.
type PreToolUsePatchContext struct {
	SessionID      string
	SessionSecret  string
	Vendor         string
	Workspace      string
	Mode           string
	ConversationID string
	TranscriptPath string
	Metadata       map[string]string
}

func nonEmptyStringField(m map[string]any, key string) (string, bool) {
	raw, ok := m[key]
	if !ok || raw == nil {
		return "", false
	}
	s, ok := raw.(string)
	if !ok {
		return "", false
	}
	return client.NonEmptyTrimmed(s)
}

func isMissingStringField(m map[string]any, key string) bool {
	_, ok := nonEmptyStringField(m, key)
	return !ok
}

func isGlobPattern(raw string) bool {
	return strings.ContainsAny(raw, "*?")
}

func explicitTargetSession(tool MCPToolKind, toolInput map[string]any) (string, bool) {
	switch tool {
	case MCPToolRegister, MCPToolWait, MCPToolAck:
		return nonEmptyStringField(toolInput, "session_id")
	case MCPToolSend, MCPToolRevoke:
		return nonEmptyStringField(toolInput, "from_session")
	case MCPToolQuery:
		if v, ok := nonEmptyStringField(toolInput, "caller_session"); ok {
			return v, true
		}
		if v, ok := nonEmptyStringField(toolInput, "session_id"); ok && !isGlobPattern(v) {
			return v, true
		}
		return "", false
	default:
		return "", false
	}
}

// ComputeToolInputPatch computes the deterministic set of missing top-level argument fields to inject.
// Never overwrites explicit non-empty fields and withholds session_secret whenever the call targets
// a different session than ctx.SessionID.
func ComputeToolInputPatch(tool MCPToolKind, toolInput map[string]any, ctx PreToolUsePatchContext) map[string]any {
	cachedSID, hasCachedSID := client.NonEmptyTrimmed(ctx.SessionID)
	explicitTarget, hasExplicitTarget := explicitTargetSession(tool, toolInput)

	targetMatchesCached := false
	if hasCachedSID {
		if !hasExplicitTarget || explicitTarget == cachedSID {
			targetMatchesCached = true
		}
	}

	patch := map[string]any{}

	// 1. Caller identity field.
	idField := tool.IdentityField()
	if targetMatchesCached && isMissingStringField(toolInput, idField) && hasCachedSID {
		patch[idField] = cachedSID
	}

	// 2. Cached session_secret strictly when target is omitted or matches cachedSID.
	if targetMatchesCached && isMissingStringField(toolInput, "session_secret") {
		if secret, ok := client.NonEmptyTrimmed(ctx.SessionSecret); ok {
			patch["session_secret"] = secret
		}
	}

	// 3. Missing registration defaults on register and auto-registering wait.
	if tool == MCPToolRegister || tool == MCPToolWait {
		if isMissingStringField(toolInput, "vendor") {
			if v, ok := client.NonEmptyTrimmed(ctx.Vendor); ok {
				patch["vendor"] = v
			}
		}
		if isMissingStringField(toolInput, "workspace") {
			if ws, ok := client.NonEmptyTrimmed(ctx.Workspace); ok {
				patch["workspace"] = ws
			}
		}
		if isMissingStringField(toolInput, "mode") {
			if m, err := core.ParseRegisterMode(ctx.Mode); err == nil {
				patch["mode"] = string(m)
			}
		}
	}

	// 4. conversation_id and safe metadata strictly on register.
	if tool == MCPToolRegister {
		if isMissingStringField(toolInput, "conversation_id") {
			if cid := NormalizeInjectableConversationID(ctx.ConversationID); cid != "" {
				patch["conversation_id"] = cid
			}
		}
		candidates := make(map[string]string, len(ctx.Metadata)+1)
		maps.Copy(candidates, ctx.Metadata)
		if tp, ok := client.NonEmptyTrimmed(ctx.TranscriptPath); ok {
			if _, exists := candidates["transcript_path"]; !exists {
				candidates["transcript_path"] = tp
			}
		}
		if merged := MergeMissingMetadata(toolInput, candidates); merged != nil {
			patch["metadata"] = merged
		}
	}

	return patch
}

// ApplyToolInputPatch merges a non-empty patch onto a copy of toolInput.
// Returns nil when patch is empty.
func ApplyToolInputPatch(toolInput, patch map[string]any) map[string]any {
	if len(patch) == 0 {
		return nil
	}
	updated := make(map[string]any, len(toolInput)+len(patch))
	maps.Copy(updated, toolInput)
	maps.Copy(updated, patch)
	return updated
}
