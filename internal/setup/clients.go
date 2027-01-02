package setup

import (
	"fmt"
	"path/filepath"
	"runtime"
	"slices"
	"sort"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core/harness"
)

// ClientKind identifies a supported `agentelegraph setup` target.
type ClientKind string

const (
	ClientAgentsWindow  ClientKind = "agents-window"
	ClientAgy           ClientKind = "agy"
	ClientClaude        ClientKind = "claude"
	ClientClaudeDesktop ClientKind = "claude-desktop"
	ClientCodex         ClientKind = "codex"
	ClientGrok          ClientKind = "grok"
	ClientOpenCode      ClientKind = "opencode"
)

// DesktopTransportPolicy describes the MCP transports supported by a desktop JSON client.
type DesktopTransportPolicy string

const (
	DesktopTransportStdioOnly         DesktopTransportPolicy = "stdio_only"
	DesktopTransportStdioOrDirectHTTP DesktopTransportPolicy = "stdio_or_direct_http"
)

// ResolveTransport resolves the effective transport written to disk given requested mode.
func (p DesktopTransportPolicy) ResolveTransport(requested MCPTransportMode) MCPTransportMode {
	if p == DesktopTransportStdioOnly {
		return MCPTransportStdioProxy
	}
	return requested
}

// DesktopJSONClientSpec is a declarative spec for a desktop client configured via mcpServers JSON.
type DesktopJSONClientSpec struct {
	Client           ClientKind
	CLIName          string
	DisplayName      string
	ResolveConfigDir func(homeDir, xdgConfigHome string) string
	ConfigFileName   string
	ServerKey        string
	TransportPolicy  DesktopTransportPolicy
}

// ConfigPath returns the resolved JSON configuration file path for this client.
func (s DesktopJSONClientSpec) ConfigPath(homeDir, xdgConfigHome string) string {
	return filepath.Join(s.ResolveConfigDir(homeDir, xdgConfigHome), s.ConfigFileName)
}

type embeddedPluginAssets struct {
	manifestPath  string
	mcpPath       string
	hooksPath     string
	sidecarPath   string
	scriptPath    string
	helperDirPath string
}

type setupClientRegistration struct {
	Client       ClientKind
	Aliases      []string
	Harness      harness.Harness
	PluginAssets embeddedPluginAssets
	DesktopSpec  *DesktopJSONClientSpec
}

// setupClientRegistry is the single canonical table of supported setup clients,
// CLI aliases, harness mappings, embedded plugin assets, and desktop JSON specs.
var setupClientRegistry = []setupClientRegistration{
	{
		Client:  ClientAgy,
		Aliases: []string{"agy", "antigravity"},
		Harness: harness.HarnessAntigravity,
		PluginAssets: embeddedPluginAssets{
			manifestPath: "plugins/antigravity/plugin.json",
			mcpPath:      "plugins/antigravity/mcp_config.json",
			hooksPath:    "plugins/antigravity/hooks.json",
			sidecarPath:  "plugins/antigravity/sidecars/agentelegraph-push/sidecar.json",
		},
	},
	{
		Client:  ClientClaude,
		Aliases: []string{"claude", "claude-code"},
		Harness: harness.HarnessClaudeCode,
		PluginAssets: embeddedPluginAssets{
			manifestPath: "plugins/claude/.claude-plugin/plugin.json",
			mcpPath:      "plugins/claude/.mcp.json",
			hooksPath:    "plugins/claude/hooks/hooks.json",
		},
	},
	{
		Client:  ClientCodex,
		Aliases: []string{"codex"},
		Harness: harness.HarnessCodex,
		PluginAssets: embeddedPluginAssets{
			manifestPath: "plugins/codex/plugin.json",
			mcpPath:      "plugins/codex/mcp.json",
			hooksPath:    "plugins/codex/hooks/hooks.json",
		},
	},
	{
		Client:  ClientGrok,
		Aliases: []string{"grok"},
		Harness: harness.HarnessGrok,
		PluginAssets: embeddedPluginAssets{
			manifestPath: "plugins/grok/plugin.json",
			mcpPath:      "plugins/grok/mcp.json",
			hooksPath:    "plugins/grok/hooks.json",
		},
	},
	{
		Client:  ClientOpenCode,
		Aliases: []string{"opencode"},
		Harness: harness.HarnessOpenCode,
		PluginAssets: embeddedPluginAssets{
			scriptPath:    "plugins/opencode/agentelegraph.ts",
			helperDirPath: "plugins/opencode/agentelegraph",
		},
	},
	{
		Client:  ClientAgentsWindow,
		Aliases: []string{"agents-window", "grok-desktop"},
		DesktopSpec: &DesktopJSONClientSpec{
			Client:           ClientAgentsWindow,
			CLIName:          "agents-window",
			DisplayName:      "Agents Window",
			ResolveConfigDir: AgentsWindowConfigDir,
			ConfigFileName:   "mcp.json",
			ServerKey:        "agentelegraph_broker",
			TransportPolicy:  DesktopTransportStdioOrDirectHTTP,
		},
	},
	{
		Client:  ClientClaudeDesktop,
		Aliases: []string{"claude-desktop"},
		DesktopSpec: &DesktopJSONClientSpec{
			Client:           ClientClaudeDesktop,
			CLIName:          "claude-desktop",
			DisplayName:      "Claude Desktop",
			ResolveConfigDir: ClaudeDesktopConfigDir,
			ConfigFileName:   "claude_desktop_config.json",
			ServerKey:        "agentelegraph_broker",
			TransportPolicy:  DesktopTransportStdioOnly,
		},
	},
}

func lookupClientRegistration(c ClientKind) (*setupClientRegistration, bool) {
	for i := range setupClientRegistry {
		if setupClientRegistry[i].Client == c {
			return &setupClientRegistry[i], true
		}
	}
	return nil, false
}

// ParseSetupClient parses a CLI `--clients` token (including `grok-desktop` alias).
func ParseSetupClient(raw string) (ClientKind, error) {
	normalized := strings.ToLower(strings.TrimSpace(raw))
	for i := range setupClientRegistry {
		if slices.Contains(setupClientRegistry[i].Aliases, normalized) {
			return setupClientRegistry[i].Client, nil
		}
	}
	return "", fmt.Errorf("invalid setup client %q (expected one of: %s)", raw, strings.Join(SupportedClientCLINames(), ", "))
}

// DeduplicateClients removes duplicate client entries while preserving first-seen order.
func DeduplicateClients(clients []ClientKind) []ClientKind {
	if len(clients) <= 1 {
		return slices.Clone(clients)
	}
	seen := make(map[ClientKind]struct{}, len(clients))
	out := make([]ClientKind, 0, len(clients))
	for _, c := range clients {
		if _, dup := seen[c]; dup {
			continue
		}
		seen[c] = struct{}{}
		out = append(out, c)
	}
	return out
}

// Harness returns the backing harness.Harness when c is a CLI harness target.
func (c ClientKind) Harness() (harness.Harness, bool) {
	reg, ok := lookupClientRegistration(c)
	if !ok || reg.Harness == "" {
		return "", false
	}
	return reg.Harness, true
}

// DesktopJSONSpec returns the DesktopJSONClientSpec when c is a desktop JSON client.
func (c ClientKind) DesktopJSONSpec() (*DesktopJSONClientSpec, bool) {
	reg, ok := lookupClientRegistration(c)
	if !ok || reg.DesktopSpec == nil {
		return nil, false
	}
	return reg.DesktopSpec, true
}

// MergeTargetPath returns the existing JSON or TOML config file path merged for this client, if any.
func (c ClientKind) MergeTargetPath(homeDir, xdgConfigHome string) (string, bool) {
	if c == ClientGrok {
		return GrokConfigPath(homeDir), true
	}
	if h, ok := c.Harness(); ok {
		adapter, found := harness.Lookup(h)
		if !found || adapter.Setup.Kind != harness.SetupLayoutOpenCodeConfig {
			return "", false
		}
		return filepath.Join(OpenCodeConfigDir(homeDir, xdgConfigHome), adapter.Setup.ConfigFileName), true
	}
	if spec, ok := c.DesktopJSONSpec(); ok {
		return spec.ConfigPath(homeDir, xdgConfigHome), true
	}
	return "", false
}

// AllSetupClients returns all supported setup clients (CLI harnesses followed by desktop JSON clients).
func AllSetupClients() []ClientKind {
	out := make([]ClientKind, len(setupClientRegistry))
	for i := range setupClientRegistry {
		out[i] = setupClientRegistry[i].Client
	}
	return out
}

// SupportedClientCLINames returns sorted `--clients` CLI labels for all supported setup clients.
func SupportedClientCLINames() []string {
	names := make([]string, len(setupClientRegistry))
	for i := range setupClientRegistry {
		names[i] = string(setupClientRegistry[i].Client)
	}
	sort.Strings(names)
	return names
}

// MCPTransportMode selects stdio proxy vs direct HTTP in generated MCP configs.
type MCPTransportMode string

const (
	MCPTransportStdioProxy MCPTransportMode = "stdio_proxy"
	MCPTransportDirectHTTP MCPTransportMode = "direct_http"
)

// DirectHTTPFallbackNotices returns warning notices for selected clients that ignore --direct-http.
func DirectHTTPFallbackNotices(clients []ClientKind, transport MCPTransportMode) []string {
	if transport != MCPTransportDirectHTTP {
		return nil
	}
	seen := map[string]struct{}{}
	var notices []string
	for _, c := range clients {
		spec, ok := c.DesktopJSONSpec()
		if !ok || spec.TransportPolicy != DesktopTransportStdioOnly {
			continue
		}
		if _, dup := seen[spec.CLIName]; dup {
			continue
		}
		seen[spec.CLIName] = struct{}{}
		notices = append(notices, fmt.Sprintf(
			"warning: %s only supports stdio MCP servers; writing `agentelegraph mcp-proxy` instead of --direct-http for %s",
			spec.DisplayName, spec.CLIName,
		))
	}
	return notices
}

// OpenCodeConfigDir returns the OpenCode configuration directory, honoring xdgConfigHome when set.
func OpenCodeConfigDir(homeDir, xdgConfigHome string) string {
	base := strings.TrimSpace(xdgConfigHome)
	if base == "" {
		base = filepath.Join(homeDir, ".config")
	}
	return filepath.Join(base, "opencode")
}

// AgentsWindowConfigDir returns the Agents Window (Cursor-compatible) config directory (~/.cursor).
func AgentsWindowConfigDir(homeDir, _ string) string {
	return filepath.Join(homeDir, ".cursor")
}

// GrokConfigPath returns the Grok Build CLI user config path (~/.grok/config.toml).
func GrokConfigPath(homeDir string) string {
	return filepath.Join(homeDir, ".grok", "config.toml")
}

// ClaudeDesktopConfigDir returns the Claude Desktop configuration directory for the current OS.
func ClaudeDesktopConfigDir(homeDir, xdgConfigHome string) string {
	if runtime.GOOS == "darwin" {
		return filepath.Join(homeDir, "Library", "Application Support", "Claude")
	}
	base := strings.TrimSpace(xdgConfigHome)
	if base == "" {
		base = filepath.Join(homeDir, ".config")
	}
	return filepath.Join(base, "Claude")
}
