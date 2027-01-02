// Package harness provides the data-driven five-harness adapter registry
// (antigravity, claude-code, codex, grok, opencode) covering programmatic
// render policies, PreToolUse hook schemas, setup layout, and launch metadata.
package harness

import (
	"slices"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/display"
)

// Environment variable names set inside interactive AI coding agent sessions.
const (
	EnvAntigravityConversationID = "ANTIGRAVITY_CONVERSATION_ID"
	EnvAntigravityLSAddress      = "ANTIGRAVITY_LS_ADDRESS"
	EnvAgyWrapped                = "AGY_WRAPPED"
	EnvClaudeCode                = "CLAUDECODE"
	EnvClaudeSessionID           = "CLAUDE_SESSION_ID"
	EnvCodexCI                   = "CODEX_CI"
	EnvCodexThreadID             = "CODEX_THREAD_ID"
	EnvGrokHome                  = "GROK_HOME"
	EnvGrokSessionID             = "GROK_SESSION_ID"
	EnvOpenCode                  = "OPENCODE"
)

// AgentContextEnvVars lists environment variables set inside interactive coding agent sessions.
var AgentContextEnvVars = []string{
	EnvAntigravityConversationID,
	EnvAntigravityLSAddress,
	EnvClaudeCode,
	EnvCodexCI,
	EnvGrokSessionID,
	EnvOpenCode,
}

// Harness identifies a supported interactive AI coding agent CLI harness.
type Harness string

const (
	HarnessAntigravity Harness = "antigravity"
	HarnessClaudeCode  Harness = "claude-code"
	HarnessCodex       Harness = "codex"
	HarnessGrok        Harness = "grok"
	HarnessOpenCode    Harness = "opencode"
)

// McpConfigSchema selects the wire schema dialect for a harness's plugin MCP config file.
type McpConfigSchema string

const (
	McpConfigSchemaLegacyClaude   McpConfigSchema = "legacy_claude"
	McpConfigSchemaAntigravity    McpConfigSchema = "antigravity"
	McpConfigSchemaAgentPluginsV1 McpConfigSchema = "agent_plugins_v1"
)

// CanonicalHookModes lists canonical agent-harness-specs hook enforcement modes in strictness order.
var CanonicalHookModes = []string{"off", "remind", "block"}

// WireEnvelopeStyle identifies the canonical agent-harness-specs hook wire envelope dialect.
type WireEnvelopeStyle string

const (
	WireEnvelopeAntigravityProtoJSON WireEnvelopeStyle = "antigravity_protojson"
	WireEnvelopeClaudeHookSpecific   WireEnvelopeStyle = "claude_hook_specific"
	WireEnvelopeCodexHookSpecific    WireEnvelopeStyle = "codex_hook_specific"
	WireEnvelopeGrokStdinJSON        WireEnvelopeStyle = "grok_stdin_json"
	WireEnvelopeOpenCodeInProcess    WireEnvelopeStyle = "opencode_in_process"
)

// HookConfigShape matches agent-harness-specs execution_model.config_shapes values.
type HookConfigShape string

const (
	HookConfigShapeFlat       HookConfigShape = "flat"
	HookConfigShapeGrouped    HookConfigShape = "grouped"
	HookConfigShapeCodeExport HookConfigShape = "code_export"
)

// SpecContract captures the canonical agent-harness-specs metadata for a harness.
type SpecContract struct {
	SpecID               string
	EnvelopeStyle        WireEnvelopeStyle
	ExitCodeBlock        *int
	ConfigShapes         []HookConfigShape
	ManifestPath         string
	HookFilePath         string
	MCPConfigPaths       []string
	MCPNamingPattern     string
	AgentPluginsStandard string
	VendorNamespaceDir   string
	LifecycleEvents      map[string]string
}

func intPtr(v int) *int {
	return &v
}

// PreToolUseHookSchema identifies the JSON envelope schema expected by a harness's PreToolUse hook stdout.
type PreToolUseHookSchema string

const (
	PreToolUseHookSchemaClaudeCode  PreToolUseHookSchema = "claude_code"
	PreToolUseHookSchemaAntigravity PreToolUseHookSchema = "antigravity"
	PreToolUseHookSchemaCodex       PreToolUseHookSchema = "codex"
	PreToolUseHookSchemaNone        PreToolUseHookSchema = "none"
)

// SetupLayoutKind distinguishes plugin-bundle harnesses from OpenCode config-directory harnesses.
type SetupLayoutKind string

const (
	SetupLayoutPluginBundle   SetupLayoutKind = "plugin_bundle"
	SetupLayoutOpenCodeConfig SetupLayoutKind = "opencode_config"
)

// SetupLayout describes the declarative installation layout consumed by `agentelegraph setup`.
type SetupLayout struct {
	Kind             SetupLayoutKind
	RootRel          []string
	ManifestRel      []string
	MCPRel           []string
	MCPSchema        McpConfigSchema
	HooksRel         []string
	SidecarRel       []string
	ConfigFileName   string
	PluginScriptRel  []string
	PluginHelpersRel []string
}

// RegisterPromptRule encodes when `agentelegraph launch` injects a Turn 1 register prompt.
type RegisterPromptRule string

const (
	// RegisterPromptIfNotPreRegOrListen injects when pre-registration is disabled or mode is listen.
	RegisterPromptIfNotPreRegOrListen RegisterPromptRule = "if_not_pre_reg_or_listen"
	// RegisterPromptIfNotPreRegisteredBeforeExec injects whenever pre-registration before exec did not occur.
	RegisterPromptIfNotPreRegisteredBeforeExec RegisterPromptRule = "if_not_pre_registered_before_exec"
	// RegisterPromptIfPreRegDisabled injects only when pre-registration is disabled.
	RegisterPromptIfPreRegDisabled RegisterPromptRule = "if_pre_reg_disabled"
)

// LaunchPromptStyle encodes how a harness CLI accepts an initial launch prompt.
type LaunchPromptStyle string

const (
	// LaunchPromptFlag appends [PromptFlag, prompt] when no existing prompt is supplied.
	LaunchPromptFlag LaunchPromptStyle = "flag"
	// LaunchPromptClaudeNameAndPositional prepends [--name, sessionName] and appends positional prompt.
	LaunchPromptClaudeNameAndPositional LaunchPromptStyle = "claude_name_and_positional"
	// LaunchPromptPositionalOrListenHint appends positional prompt or pre-registered listen hint.
	LaunchPromptPositionalOrListenHint LaunchPromptStyle = "positional_or_listen_hint"
)

// LaunchArgInput holds pure inputs for assembling a harness's launch CLI argument vector.
type LaunchArgInput struct {
	FilteredExtraArgs    []string
	SessionName          *string
	Mode                 core.RegisterMode
	Prompt               string
	HasExistingPrompt    bool
	InjectRegisterPrompt bool
	PreRegisteredHint    string
}

// Adapter is a pure data-driven specification for one supported coding agent harness.
type Adapter struct {
	Harness                        Harness
	CanonicalVendorLabel           string
	BinaryName                     string
	StateSubdir                    string
	AmbientSessionIDEnvVar         string
	FreshLaunchScrubEnvVars        []string
	SupportsLaunchPreRegister      bool
	Aliases                        []string
	DefaultSupportsClaudeChannel   bool
	DisplayCapability              display.DisplayCapability
	PreToolUseHookSchema           PreToolUseHookSchema
	Spec                           SpecContract
	Setup                          SetupLayout
	RenameHint                     string
	SessionTitleFlags              []string
	PromptFlagPrefixes             []string
	LaunchPromptFlag               string
	LaunchPromptStyle              LaunchPromptStyle
	RegisterPromptRule             RegisterPromptRule
	SupportsSurfaceContinueRewrite bool
	SupportsContinueResume         bool
	ContinueUnsupportedReason      string
	LiveListenerGraceSecs          uint64
	NeedsAgyStartupRetry           bool
	LiveTestSessionID              string
}

// ShouldEchoRendered resolves whether the broker should emit echo_rendered: true under policy.
func (a Adapter) ShouldEchoRendered(policy display.ProgrammaticRenderPolicy) bool {
	return a.DisplayCapability.ShouldEchoRendered(policy)
}

// ShouldInjectRegisterPrompt decides whether `agentelegraph launch` injects a Turn 1 register prompt.
func (a Adapter) ShouldInjectRegisterPrompt(mode core.RegisterMode, preRegistrationEnabled, preRegisteredBeforeExec bool) bool {
	switch a.RegisterPromptRule {
	case RegisterPromptIfNotPreRegOrListen:
		return !preRegistrationEnabled || mode == core.RegisterModeListen
	case RegisterPromptIfNotPreRegisteredBeforeExec:
		return !preRegisteredBeforeExec
	case RegisterPromptIfPreRegDisabled:
		return !preRegistrationEnabled
	default:
		return !preRegistrationEnabled
	}
}

// FormatMCPToolName renders an MCP tool name according to this harness's canonical mcp_naming pattern.
func (a Adapter) FormatMCPToolName(server, tool string) string {
	if a.Spec.MCPNamingPattern == "" {
		return tool
	}
	r := strings.NewReplacer("<server>", server, "<tool>", tool)
	return r.Replace(a.Spec.MCPNamingPattern)
}

// BuildLaunchArgs purely assembles the harness CLI argument vector for `agentelegraph launch`.
func (a Adapter) BuildLaunchArgs(input LaunchArgInput) []string {
	out := make([]string, 0, len(input.FilteredExtraArgs)+4)
	switch a.LaunchPromptStyle {
	case LaunchPromptFlag:
		out = append(out, input.FilteredExtraArgs...)
		if !input.HasExistingPrompt && input.InjectRegisterPrompt && a.LaunchPromptFlag != "" {
			out = append(out, a.LaunchPromptFlag, input.Prompt)
		}
	case LaunchPromptClaudeNameAndPositional:
		if input.SessionName != nil && *input.SessionName != "" {
			out = append(out, "--name", *input.SessionName)
		}
		out = append(out, input.FilteredExtraArgs...)
		if input.InjectRegisterPrompt {
			out = append(out, input.Prompt)
		}
	case LaunchPromptPositionalOrListenHint:
		out = append(out, input.FilteredExtraArgs...)
		if input.InjectRegisterPrompt {
			out = append(out, input.Prompt)
		} else if input.Mode == core.RegisterModeListen && input.PreRegisteredHint != "" {
			out = append(out, input.PreRegisteredHint)
		}
	default:
		out = append(out, input.FilteredExtraArgs...)
	}
	return out
}

func aliasesForVendor(canonical string) []string {
	all := core.CanonicalVendorAliases()
	out := make([]string, 0, 4)
	for alias, target := range all {
		if target == canonical {
			out = append(out, alias)
		}
	}
	slices.Sort(out)
	return out
}

// registry is the canonical data-driven five-harness adapter table.
var registry = []Adapter{
	{
		Harness:              HarnessAntigravity,
		CanonicalVendorLabel: "antigravity",
		BinaryName:           "agy",
		StateSubdir:          "antigravity",
		Aliases:              aliasesForVendor("antigravity"),
		DisplayCapability:    display.DisplayCapabilityProgrammaticInlineMarkdown,
		PreToolUseHookSchema: PreToolUseHookSchemaAntigravity,
		Spec: SpecContract{
			SpecID:               "antigravity-cli",
			EnvelopeStyle:        WireEnvelopeAntigravityProtoJSON,
			ExitCodeBlock:        intPtr(0),
			ConfigShapes:         []HookConfigShape{HookConfigShapeFlat, HookConfigShapeGrouped},
			ManifestPath:         "plugin.json",
			HookFilePath:         "hooks.json",
			MCPConfigPaths:       []string{"mcp_config.json"},
			MCPNamingPattern:     "mcp_<server>_<tool>",
			AgentPluginsStandard: "1.1.0",
			VendorNamespaceDir:   "com.google.antigravity",
			LifecycleEvents: map[string]string{
				"session.start":        "SessionStart",
				"prompt.before_submit": "PreInvocation",
				"model.before_call":    "PreInvocation",
				"model.after_call":     "PostInvocation",
				"tool.before_execute":  "PreToolUse",
				"tool.after_execute":   "PostToolUse",
				"turn.before_stop":     "Stop",
			},
		},
		Setup: SetupLayout{
			Kind:        SetupLayoutPluginBundle,
			RootRel:     []string{".gemini", "config", "plugins", "agentelegraph"},
			ManifestRel: []string{"plugin.json"},
			MCPRel:      []string{"mcp_config.json"},
			MCPSchema:   McpConfigSchemaAntigravity,
			HooksRel:    []string{"hooks.json"},
			SidecarRel:  []string{"sidecars", "agentelegraph-push", "sidecar.json"},
		},
		RenameHint:                     "run `agentelegraph session-title --ensure` or `/rename <name>`",
		SessionTitleFlags:              []string{"--session-title"},
		PromptFlagPrefixes:             []string{"--prompt-interactive", "-i"},
		LaunchPromptFlag:               "--prompt-interactive",
		LaunchPromptStyle:              LaunchPromptFlag,
		RegisterPromptRule:             RegisterPromptIfNotPreRegOrListen,
		SupportsSurfaceContinueRewrite: true,
		SupportsContinueResume:         true,
		LiveListenerGraceSecs:          45,
		NeedsAgyStartupRetry:           true,
		LiveTestSessionID:              "agy-test",
	},
	{
		Harness:                      HarnessClaudeCode,
		CanonicalVendorLabel:         "claude-code",
		BinaryName:                   "claude",
		StateSubdir:                  "secrets",
		AmbientSessionIDEnvVar:       EnvClaudeSessionID,
		Aliases:                      aliasesForVendor("claude-code"),
		DefaultSupportsClaudeChannel: true,
		DisplayCapability:            display.DisplayCapabilityProgrammaticChannelAndHook,
		PreToolUseHookSchema:         PreToolUseHookSchemaClaudeCode,
		Spec: SpecContract{
			SpecID:           "claude-code",
			EnvelopeStyle:    WireEnvelopeClaudeHookSpecific,
			ExitCodeBlock:    intPtr(2),
			ConfigShapes:     []HookConfigShape{HookConfigShapeGrouped, HookConfigShapeCodeExport},
			ManifestPath:     ".claude-plugin/plugin.json",
			HookFilePath:     "hooks/hooks.json",
			MCPConfigPaths:   []string{".mcp.json", ".claude-plugin/plugin.json"},
			MCPNamingPattern: "mcp__<server>__<tool>",
			LifecycleEvents: map[string]string{
				"session.start":        "SessionStart",
				"prompt.before_submit": "UserPromptSubmit",
				"tool.before_execute":  "PreToolUse",
				"tool.after_execute":   "PostToolUse",
				"turn.before_stop":     "Stop",
			},
		},
		Setup: SetupLayout{
			Kind:        SetupLayoutPluginBundle,
			RootRel:     []string{".claude", "plugins", "agentelegraph"},
			ManifestRel: []string{".claude-plugin", "plugin.json"},
			MCPRel:      []string{".mcp.json"},
			MCPSchema:   McpConfigSchemaLegacyClaude,
			HooksRel:    []string{"hooks", "hooks.json"},
		},
		RenameHint:             "run `/rename <name>`",
		SessionTitleFlags:      []string{"--session-title", "--name"},
		LaunchPromptStyle:      LaunchPromptClaudeNameAndPositional,
		RegisterPromptRule:     RegisterPromptIfNotPreRegOrListen,
		SupportsContinueResume: true,
		LiveListenerGraceSecs:  45,
		LiveTestSessionID:      "claude-test",
	},
	{
		Harness:                   HarnessCodex,
		CanonicalVendorLabel:      "codex",
		BinaryName:                "codex",
		StateSubdir:               "codex",
		FreshLaunchScrubEnvVars:   []string{EnvCodexThreadID},
		SupportsLaunchPreRegister: true,
		Aliases:                   aliasesForVendor("codex"),
		DisplayCapability:         display.DisplayCapabilitySkillEcho,
		PreToolUseHookSchema:      PreToolUseHookSchemaCodex,
		Spec: SpecContract{
			SpecID:               "codex",
			EnvelopeStyle:        WireEnvelopeCodexHookSpecific,
			ExitCodeBlock:        intPtr(2),
			ConfigShapes:         []HookConfigShape{HookConfigShapeGrouped},
			ManifestPath:         "plugin.json",
			HookFilePath:         "hooks/hooks.json",
			MCPConfigPaths:       []string{"mcp.json", ".mcp.json"},
			MCPNamingPattern:     "mcp__<server>__<tool>",
			AgentPluginsStandard: "1.0.0",
			VendorNamespaceDir:   "extensions.com.openai",
			LifecycleEvents: map[string]string{
				"session.start":        "SessionStart",
				"prompt.before_submit": "UserPromptSubmit",
				"tool.before_execute":  "PreToolUse",
				"tool.after_execute":   "PostToolUse",
				"turn.before_stop":     "Stop",
			},
		},
		Setup: SetupLayout{
			Kind:        SetupLayoutPluginBundle,
			RootRel:     []string{".codex", "plugins", "agentelegraph"},
			ManifestRel: []string{"plugin.json"},
			MCPRel:      []string{"mcp.json"},
			MCPSchema:   McpConfigSchemaAgentPluginsV1,
			HooksRel:    []string{"hooks", "hooks.json"},
		},
		RenameHint:                "name the Codex session first",
		SessionTitleFlags:         []string{"--session-title"},
		LaunchPromptStyle:         LaunchPromptPositionalOrListenHint,
		RegisterPromptRule:        RegisterPromptIfNotPreRegisteredBeforeExec,
		SupportsContinueResume:    false,
		ContinueUnsupportedReason: "codex CLI does not support --continue resume flag",
		LiveListenerGraceSecs:     15,
		LiveTestSessionID:         "codex-test",
	},
	{
		Harness:                   HarnessGrok,
		CanonicalVendorLabel:      "grok",
		BinaryName:                "grok",
		StateSubdir:               "grok",
		AmbientSessionIDEnvVar:    EnvGrokSessionID,
		FreshLaunchScrubEnvVars:   []string{EnvGrokSessionID},
		SupportsLaunchPreRegister: false,
		Aliases:                   aliasesForVendor("grok"),
		DisplayCapability:         display.DisplayCapabilitySkillEcho,
		PreToolUseHookSchema:      PreToolUseHookSchemaClaudeCode,
		Spec: SpecContract{
			SpecID:             "grok-build",
			EnvelopeStyle:      WireEnvelopeGrokStdinJSON,
			ExitCodeBlock:      intPtr(2),
			ConfigShapes:       []HookConfigShape{HookConfigShapeGrouped},
			ManifestPath:       "plugin.json",
			HookFilePath:       "hooks/hooks.json",
			MCPConfigPaths:     []string{".mcp.json", "plugin.json"},
			MCPNamingPattern:   "<server>__<tool>",
			VendorNamespaceDir: ".grok-plugin",
			LifecycleEvents: map[string]string{
				"session.start":        "SessionStart",
				"prompt.before_submit": "UserPromptSubmit",
				"tool.before_execute":  "PreToolUse",
				"tool.after_execute":   "PostToolUse",
				"turn.before_stop":     "Stop",
			},
		},
		Setup: SetupLayout{
			Kind:        SetupLayoutPluginBundle,
			RootRel:     []string{".grok", "plugins", "agentelegraph"},
			ManifestRel: []string{"plugin.json"},
			MCPRel:      []string{"mcp.json"},
			MCPSchema:   McpConfigSchemaAgentPluginsV1,
			HooksRel:    []string{"hooks.json"},
		},
		RenameHint:             "run `/rename <name>`",
		SessionTitleFlags:      []string{"--session-title"},
		LaunchPromptStyle:      LaunchPromptPositionalOrListenHint,
		RegisterPromptRule:     RegisterPromptIfNotPreRegOrListen,
		SupportsContinueResume: true,
		LiveListenerGraceSecs:  15,
		LiveTestSessionID:      "grok-test",
	},
	{
		Harness:              HarnessOpenCode,
		CanonicalVendorLabel: "opencode",
		BinaryName:           "opencode",
		StateSubdir:          "opencode",
		Aliases:              aliasesForVendor("opencode"),
		DisplayCapability:    display.DisplayCapabilityProgrammaticTuiToast,
		PreToolUseHookSchema: PreToolUseHookSchemaNone,
		Spec: SpecContract{
			SpecID:           "opencode",
			EnvelopeStyle:    WireEnvelopeOpenCodeInProcess,
			ExitCodeBlock:    nil,
			ConfigShapes:     []HookConfigShape{HookConfigShapeCodeExport},
			ManifestPath:     "package.json",
			HookFilePath:     "server.ts",
			MCPNamingPattern: "<server>_<tool>",
			LifecycleEvents: map[string]string{
				"session.start":       "session.created",
				"session.end":         "session.deleted",
				"tool.before_execute": `ctx.tool.hook("execute.before")`,
				"tool.after_execute":  `ctx.tool.hook("execute.after")`,
			},
		},
		Setup: SetupLayout{
			Kind:             SetupLayoutOpenCodeConfig,
			RootRel:          []string{".config", "opencode"},
			ConfigFileName:   "opencode.json",
			PluginScriptRel:  []string{"plugins", "agentelegraph.ts"},
			PluginHelpersRel: []string{"plugins", "agentelegraph"},
		},
		RenameHint:             "rename the OpenCode session first",
		SessionTitleFlags:      []string{"--session-title"},
		PromptFlagPrefixes:     []string{"--prompt"},
		LaunchPromptFlag:       "--prompt",
		LaunchPromptStyle:      LaunchPromptFlag,
		RegisterPromptRule:     RegisterPromptIfPreRegDisabled,
		SupportsContinueResume: true,
		LiveListenerGraceSecs:  45,
		LiveTestSessionID:      "opencode-test",
	},
}

// All returns a copy of all five canonical harness adapters in deterministic order.
func All() []Adapter {
	out := make([]Adapter, len(registry))
	copy(out, registry)
	return out
}

// Lookup returns the Adapter for a canonical Harness value.
func Lookup(h Harness) (Adapter, bool) {
	for _, a := range registry {
		if a.Harness == h {
			return a, true
		}
	}
	return Adapter{}, false
}

// LookupBySpecID returns the Adapter matching a canonical agent-harness-specs harness ID.
func LookupBySpecID(specID string) (Adapter, bool) {
	normalized := strings.ToLower(strings.TrimSpace(specID))
	if normalized == "" {
		return Adapter{}, false
	}
	for _, a := range registry {
		if a.Spec.SpecID == normalized {
			return a, true
		}
	}
	return Adapter{}, false
}

// Parse resolves a case-insensitive vendor or CLI alias into a known Harness.
func Parse(raw string) (Harness, bool) {
	normalized := strings.ToLower(strings.TrimSpace(raw))
	if normalized == "" {
		return "", false
	}
	for _, a := range registry {
		if slices.Contains(a.Aliases, normalized) {
			return a.Harness, true
		}
	}
	return "", false
}

// LookupByAlias resolves a case-insensitive vendor or CLI alias directly into its Adapter.
func LookupByAlias(raw string) (Adapter, bool) {
	h, ok := Parse(raw)
	if !ok {
		return Adapter{}, false
	}
	return Lookup(h)
}

// DisplayCapabilityForVendor resolves the programmatic display capability for a ClientVendor,
// falling back to SkillEcho for unknown/custom vendors.
func DisplayCapabilityForVendor(vendor core.ClientVendor) display.DisplayCapability {
	return DisplayCapabilityForRawVendor(vendor.String())
}

// DisplayCapabilityForRawVendor resolves the programmatic display capability for a raw vendor label.
func DisplayCapabilityForRawVendor(raw string) display.DisplayCapability {
	if adapter, ok := LookupByAlias(raw); ok {
		return adapter.DisplayCapability
	}
	return display.DisplayCapabilitySkillEcho
}
