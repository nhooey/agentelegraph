package setup

import (
	"fmt"
	"path/filepath"
	"runtime"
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

// ParseSetupClient parses a CLI `--clients` token (including `grok-desktop` alias).
func ParseSetupClient(raw string) (ClientKind, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "agents-window", "grok-desktop":
		return ClientAgentsWindow, nil
	case "agy", "antigravity":
		return ClientAgy, nil
	case "claude", "claude-code":
		return ClientClaude, nil
	case "claude-desktop":
		return ClientClaudeDesktop, nil
	case "codex":
		return ClientCodex, nil
	case "grok":
		return ClientGrok, nil
	case "opencode":
		return ClientOpenCode, nil
	default:
		return "", fmt.Errorf("invalid setup client %q (expected one of: %s)", raw, strings.Join(SupportedClientCLINames(), ", "))
	}
}

// HarnessForClient returns the backing harness.Harness when c is a CLI harness target.
func (c ClientKind) Harness() (harness.Harness, bool) {
	switch c {
	case ClientAgy:
		return harness.HarnessAntigravity, true
	case ClientClaude:
		return harness.HarnessClaudeCode, true
	case ClientCodex:
		return harness.HarnessCodex, true
	case ClientGrok:
		return harness.HarnessGrok, true
	case ClientOpenCode:
		return harness.HarnessOpenCode, true
	default:
		return "", false
	}
}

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

var desktopJSONClients = []DesktopJSONClientSpec{
	{
		Client:           ClientAgentsWindow,
		CLIName:          "agents-window",
		DisplayName:      "Agents Window",
		ResolveConfigDir: AgentsWindowConfigDir,
		ConfigFileName:   "mcp.json",
		ServerKey:        "agentelegraph_broker",
		TransportPolicy:  DesktopTransportStdioOrDirectHTTP,
	},
	{
		Client:           ClientClaudeDesktop,
		CLIName:          "claude-desktop",
		DisplayName:      "Claude Desktop",
		ResolveConfigDir: ClaudeDesktopConfigDir,
		ConfigFileName:   "claude_desktop_config.json",
		ServerKey:        "agentelegraph_broker",
		TransportPolicy:  DesktopTransportStdioOnly,
	},
}

// DesktopJSONSpec returns the DesktopJSONClientSpec when c is a desktop JSON client.
func (c ClientKind) DesktopJSONSpec() (*DesktopJSONClientSpec, bool) {
	for i := range desktopJSONClients {
		if desktopJSONClients[i].Client == c {
			return &desktopJSONClients[i], true
		}
	}
	return nil, false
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
	out := []ClientKind{
		ClientAgy,
		ClientClaude,
		ClientCodex,
		ClientGrok,
		ClientOpenCode,
		ClientAgentsWindow,
		ClientClaudeDesktop,
	}
	return out
}

// SupportedClientCLINames returns sorted `--clients` CLI labels for all supported setup clients.
func SupportedClientCLINames() []string {
	all := AllSetupClients()
	names := make([]string, len(all))
	for i, c := range all {
		names[i] = string(c)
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
