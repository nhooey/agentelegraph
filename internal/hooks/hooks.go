// Package hooks implements fast-path harness lifecycle hooks across Antigravity,
// Claude Code, Codex, and Grok Build with agent-harness-specs aligned wire envelopes,
// XDG 0o600 credential caching, and Antigravity display queue draining.
package hooks

import (
	"fmt"
	"net"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/nhooey/agentelegraph/internal/broker"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/config"
	"github.com/nhooey/agentelegraph/internal/core/display"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/mux"
)

const (
	// EnvDisable disables hooks when set to a truthy value (1, true, yes, on).
	EnvDisable = "AGENTELEGRAPH_DISABLE"

	// EnvLaunchResumeToken carries a single-use launch resume token for Antigravity --continue.
	EnvLaunchResumeToken = "AGENTELEGRAPH_LAUNCH_RESUME_TOKEN"
)

// IsDisableEnvValue reports whether raw is a truthy disable flag (1, true, yes, on).
func IsDisableEnvValue(raw string) bool {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "1", "true", "yes", "on":
		return true
	default:
		return false
	}
}

// IsHooksDisabledFromEnv reports whether AGENTELEGRAPH_DISABLE is set to a truthy value.
func IsHooksDisabledFromEnv() bool {
	v, ok := os.LookupEnv(EnvDisable)
	return ok && IsDisableEnvValue(v)
}

// NowUnixMs returns the current wall-clock Unix timestamp in milliseconds.
func NowUnixMs() int64 {
	return time.Now().UnixMilli()
}

// LoadEffectiveConfigOrDefaults loads effective environment configuration,
// falling back to shipped defaults when environment loading fails.
func LoadEffectiveConfigOrDefaults() (*config.EffectiveConfig, bool) {
	effective, err := config.LoadFromEnvironment(nil, config.FlagOverrides{})
	if err != nil {
		effective, err = config.LoadShippedDefaults()
		if err != nil {
			return nil, false
		}
	}
	return &effective, true
}

// BrokerBaseURLFromConfig formats the loopback HTTP base URL from cfg.Server.
func BrokerBaseURLFromConfig(cfg config.AppConfig) string {
	return "http://" + net.JoinHostPort(cfg.Server.Host, strconv.Itoa(int(cfg.Server.Port)))
}

// ResolveBrokerBaseURLFromConfig resolves the loopback broker HTTP base URL from
// effective environment configuration, falling back to shipped defaults.
func ResolveBrokerBaseURLFromConfig() string {
	effective, ok := LoadEffectiveConfigOrDefaults()
	if !ok {
		return ""
	}
	return BrokerBaseURLFromConfig(effective.Config)
}

// EffectiveDisplayFormat loads the effective DisplayFormat from environment config,
// falling back to shipped defaults.
func EffectiveDisplayFormat() display.DisplayFormat {
	effective, ok := LoadEffectiveConfigOrDefaults()
	if !ok {
		return display.DefaultDisplayFormat()
	}
	return broker.DisplayFormatFromConfig(effective.Config.Display)
}

// CollectMuxPaneMetadataFromEnv collects safe local multiplexer metadata (e.g. tmux_pane) from env.
func CollectMuxPaneMetadataFromEnv() map[string]string {
	out := map[string]string{}
	if pane := client.ReadNonEmptyEnv(client.EnvTmuxPane); pane != "" {
		out["tmux_pane"] = pane
	}
	return out
}

// SyncMuxTitleFromEnv best-effort updates the multiplexer or terminal title
// according to effective multiplexer configuration.
func SyncMuxTitleFromEnv(title string) {
	mux.SyncTitleFromEnv(title)
}

// HookDecisionKind classifies the outcome of a PreToolUse parity/patching hook.
type HookDecisionKind string

const (
	DecisionAllow                 HookDecisionKind = "allow"
	DecisionAllowWithUpdatedInput HookDecisionKind = "allow_with_updated_input"
	DecisionDeny                  HookDecisionKind = "deny"
)

// HookDecision is the outcome of a PreToolUse session-name parity check and argument patch.
type HookDecision struct {
	Kind         HookDecisionKind
	UpdatedInput map[string]any
	Reason       string
}

// AllowDecision constructs a plain HookDecision allow.
func AllowDecision() HookDecision {
	return HookDecision{Kind: DecisionAllow}
}

// AllowWithUpdatedInputDecision constructs an allow decision carrying patched input fields.
func AllowWithUpdatedInputDecision(updated map[string]any) HookDecision {
	return HookDecision{
		Kind:         DecisionAllowWithUpdatedInput,
		UpdatedInput: updated,
	}
}

// DenyDecision constructs a deny decision with a human-readable reason.
func DenyDecision(reason string) HookDecision {
	return HookDecision{
		Kind:   DecisionDeny,
		Reason: reason,
	}
}

// ToHookJSON serializes this decision according to h's PreToolUse JSON stdout schema.
func (d HookDecision) ToHookJSON(h harness.Harness) map[string]any {
	adapter, ok := harness.Lookup(h)
	if !ok {
		return nil
	}
	switch adapter.PreToolUseHookSchema {
	case harness.PreToolUseHookSchemaClaudeCode:
		return d.ToPreToolUseJSON()
	case harness.PreToolUseHookSchemaAntigravity:
		return d.ToAntigravityPreToolUseJSON()
	case harness.PreToolUseHookSchemaCodex:
		return d.ToCodexPreToolUseJSON()
	default:
		return nil
	}
}

// ToCodexPreToolUseJSON serializes a PreToolUse decision in Codex's codex_hook_specific envelope.
func (d HookDecision) ToCodexPreToolUseJSON() map[string]any {
	if d.Kind == DecisionAllow {
		return map[string]any{"continue": true}
	}
	return d.ToPreToolUseJSON()
}

// ToPreToolUseJSON serializes a deny or updated-input allow decision as the Claude Code PreToolUse JSON envelope.
// Plain Allow returns nil (no stdout emitted).
func (d HookDecision) ToPreToolUseJSON() map[string]any {
	switch d.Kind {
	case DecisionAllow:
		return nil
	case DecisionAllowWithUpdatedInput:
		return map[string]any{
			"hookSpecificOutput": map[string]any{
				"hookEventName":      "PreToolUse",
				"permissionDecision": "allow",
				"updatedInput":       d.UpdatedInput,
			},
		}
	case DecisionDeny:
		return map[string]any{
			"hookSpecificOutput": map[string]any{
				"hookEventName":            "PreToolUse",
				"permissionDecision":       "deny",
				"permissionDecisionReason": d.Reason,
			},
		}
	default:
		return nil
	}
}

// ToAntigravityPreToolUseJSON serializes an allow or deny decision in Antigravity's strict protojson schema.
func (d HookDecision) ToAntigravityPreToolUseJSON() map[string]any {
	switch d.Kind {
	case DecisionAllow:
		return map[string]any{"decision": "allow"}
	case DecisionAllowWithUpdatedInput:
		return map[string]any{
			"decision":  "allow",
			"overwrite": d.UpdatedInput,
		}
	case DecisionDeny:
		return map[string]any{
			"decision": "deny",
			"reason":   d.Reason,
		}
	default:
		return map[string]any{"decision": "allow"}
	}
}

// ValidateSessionNameParity ensures a native session title exists and matches requestedSessionID.
func ValidateSessionNameParity(requestedSessionID, nativeTitle, renameHint string) HookDecision {
	title, hasTitle := client.NonEmptyTrimmed(nativeTitle)
	if !hasTitle {
		return DenyDecision(fmt.Sprintf(
			"no native session name is set; name this session first (%s), then call `register` with that exact `session_id`",
			renameHint,
		))
	}
	requested, hasReq := client.NonEmptyTrimmed(requestedSessionID)
	if !hasReq {
		return DenyDecision(fmt.Sprintf(
			"`register` must specify `session_id` equal to this session's native name (%q)",
			title,
		))
	}
	if requested != title {
		return DenyDecision(fmt.Sprintf(
			"`session_id` (%q) does not match this session's native name (%q); pass `session_id: %q` or rename the session first (%s)",
			requested, title, title, renameHint,
		))
	}
	return AllowDecision()
}

// MatchesMCPToolName reports whether toolName matches canonical either directly or with a
// broker-namespaced MCP prefix (containing "agentelegraph" or "broker") and separator (_, :, /).
func MatchesMCPToolName(toolName, canonical string) bool {
	if toolName == canonical {
		return true
	}
	prefix, ok := strings.CutSuffix(toolName, canonical)
	if !ok || prefix == "" {
		return false
	}
	last := prefix[len(prefix)-1]
	if last != '_' && last != ':' && last != '/' {
		return false
	}
	lower := strings.ToLower(prefix)
	return strings.Contains(lower, "agentelegraph") || strings.Contains(lower, "broker")
}

// IsRegisterToolName reports whether toolName targets agentelegraph's register tool.
func IsRegisterToolName(toolName string) bool {
	return MatchesMCPToolName(toolName, "register")
}

// IsWaitToolName reports whether toolName targets agentelegraph's wait tool.
func IsWaitToolName(toolName string) bool {
	return MatchesMCPToolName(toolName, "wait")
}
