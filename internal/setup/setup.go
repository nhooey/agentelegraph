// Package setup implements the non-Nix installer (`agentelegraph setup`) embedding
// tracked plugin manifests, MCP configs, hooks, sidecars, shared skill, and launchd plist.
package setup

import (
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"sort"
	"strconv"
	"strings"

	toml "github.com/pelletier/go-toml/v2"

	"github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	defaultBrokerHost    = "127.0.0.1"
	defaultBrokerPort    = uint16(7337)
	defaultBrokerMCPPath = "/mcp"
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

// PlannedFile is a single file planned for installation by `agentelegraph setup`.
type PlannedFile struct {
	Path     string
	Contents string
}

// SetupErrorKind classifies setup planning and write errors.
type SetupErrorKind string

const (
	SetupErrNixManagedPath        SetupErrorKind = "nix_managed_path"
	SetupErrReadIO                SetupErrorKind = "read_io"
	SetupErrInvalidExistingConfig SetupErrorKind = "invalid_existing_config"
	SetupErrWriteIO               SetupErrorKind = "write_io"
)

// SetupError is returned by setup planning and apply functions.
type SetupError struct {
	Kind   SetupErrorKind
	Path   string
	Target string
	Reason string
	Cause  error
}

func (e *SetupError) Error() string {
	switch e.Kind {
	case SetupErrNixManagedPath:
		return fmt.Sprintf("refusing to overwrite Nix-managed symlink %s -> %s", e.Path, e.Target)
	case SetupErrReadIO:
		return fmt.Sprintf("failed to read %s: %v", e.Path, e.Cause)
	case SetupErrInvalidExistingConfig:
		return fmt.Sprintf("failed to merge existing JSON config %s: %s", e.Path, e.Reason)
	case SetupErrWriteIO:
		return fmt.Sprintf("failed to write %s: %s", e.Path, e.Reason)
	default:
		return fmt.Sprintf("setup error at %s: %s", e.Path, e.Reason)
	}
}

func (e *SetupError) Unwrap() error {
	return e.Cause
}

// SetupPlanInput holds inputs for computing the deterministic setup file plan.
type SetupPlanInput struct {
	Clients        []ClientKind
	InstallService bool
	HomeDir        string
	XDGConfigHome  string
	BinPath        string
	BrokerURL      string
	ConfigPath     string
	Transport      MCPTransportMode
}

type embeddedPluginAssets struct {
	manifestPath  string
	mcpPath       string
	hooksPath     string
	sidecarPath   string
	scriptPath    string
	helperDirPath string
}

var harnessPluginAssetPaths = map[harness.Harness]embeddedPluginAssets{
	harness.HarnessAntigravity: {
		manifestPath: "plugins/antigravity/plugin.json",
		mcpPath:      "plugins/antigravity/mcp_config.json",
		hooksPath:    "plugins/antigravity/hooks.json",
		sidecarPath:  "plugins/antigravity/sidecars/agentelegraph-push/sidecar.json",
	},
	harness.HarnessClaudeCode: {
		manifestPath: "plugins/claude/.claude-plugin/plugin.json",
		mcpPath:      "plugins/claude/.mcp.json",
		hooksPath:    "plugins/claude/hooks/hooks.json",
	},
	harness.HarnessCodex: {
		manifestPath: "plugins/codex/.codex-plugin/plugin.json",
		mcpPath:      "plugins/codex/.mcp.json",
	},
	harness.HarnessGrok: {
		manifestPath: "plugins/grok/plugin.json",
		mcpPath:      "plugins/grok/mcp.json",
		hooksPath:    "plugins/grok/hooks.json",
	},
	harness.HarnessOpenCode: {
		scriptPath:    "plugins/opencode/agentelegraph.ts",
		helperDirPath: "plugins/opencode/agentelegraph",
	},
}

func readEmbeddedPluginAsset(relPath string) (string, error) {
	if relPath == "" {
		return "", nil
	}
	raw, err := fs.ReadFile(agentelegraph.PluginsFS, relPath)
	if err != nil {
		return "", fmt.Errorf("read embedded plugin asset %q: %w", relPath, err)
	}
	return string(raw), nil
}

func planEmbeddedDirFiles(embedRoot, destRoot string) ([]PlannedFile, error) {
	cleanRoot := strings.TrimSuffix(embedRoot, "/")
	var files []PlannedFile
	err := fs.WalkDir(agentelegraph.PluginsFS, cleanRoot, func(path string, d fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if d.IsDir() || !d.Type().IsRegular() {
			return nil
		}
		rel, ok := strings.CutPrefix(path, cleanRoot+"/")
		if !ok {
			return nil
		}
		content, err := readEmbeddedPluginAsset(path)
		if err != nil {
			return err
		}
		files = append(files, PlannedFile{
			Path:     filepath.Join(destRoot, filepath.FromSlash(rel)),
			Contents: content,
		})
		return nil
	})
	if err != nil {
		return nil, fmt.Errorf("walk embedded plugin dir %q: %w", embedRoot, err)
	}
	return files, nil
}

// PlanSetup purely computes the deterministic list of files `agentelegraph setup` will write
// with zero filesystem I/O.
func PlanSetup(input SetupPlanInput, existingFiles map[string]string) ([]PlannedFile, error) {
	transport := input.Transport
	if transport == "" {
		transport = MCPTransportStdioProxy
	}
	var files []PlannedFile

	for _, c := range input.Clients {
		if h, ok := c.Harness(); ok {
			adapter, found := harness.Lookup(h)
			if !found {
				continue
			}
			planned, err := planHarnessSetup(adapter, input, transport, existingFiles)
			if err != nil {
				return nil, err
			}
			files = append(files, planned...)
			continue
		}
		if spec, ok := c.DesktopJSONSpec(); ok {
			planned, err := planDesktopJSONSetup(*spec, input, transport, existingFiles)
			if err != nil {
				return nil, err
			}
			files = append(files, planned)
		}
	}

	if input.InstallService {
		logDir := filepath.Join(input.HomeDir, "Library", "Logs")
		extraArgs := ServeExtraArgs(input.BrokerURL, input.ConfigPath)
		plist := RenderLaunchdPlistWithArgs(input.BinPath, logDir, extraArgs)
		files = append(files, PlannedFile{
			Path:     LaunchdPlistPath(input.HomeDir),
			Contents: plist,
		})
	}

	return files, nil
}

// PlanSetupFromDisk reads existing JSON config files for selected merge targets, then delegates to PlanSetup.
func PlanSetupFromDisk(input SetupPlanInput) ([]PlannedFile, error) {
	existing := map[string]string{}
	for _, c := range input.Clients {
		targetPath, ok := c.MergeTargetPath(input.HomeDir, input.XDGConfigHome)
		if !ok {
			continue
		}
		if _, already := existing[targetPath]; already {
			continue
		}
		raw, err := os.ReadFile(targetPath)
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				continue
			}
			return nil, &SetupError{
				Kind:  SetupErrReadIO,
				Path:  targetPath,
				Cause: err,
			}
		}
		existing[targetPath] = string(raw)
	}
	return PlanSetup(input, existing)
}

func joinSegments(base string, segs []string) string {
	parts := make([]string, 0, len(segs)+1)
	parts = append(parts, base)
	parts = append(parts, segs...)
	return filepath.Join(parts...)
}

func planHarnessSetup(
	adapter harness.Adapter,
	input SetupPlanInput,
	transport MCPTransportMode,
	existingFiles map[string]string,
) ([]PlannedFile, error) {
	assets := harnessPluginAssetPaths[adapter.Harness]
	var files []PlannedFile

	switch adapter.Setup.Kind {
	case harness.SetupLayoutPluginBundle:
		root := joinSegments(input.HomeDir, adapter.Setup.RootRel)
		if assets.manifestPath != "" && len(adapter.Setup.ManifestRel) > 0 {
			content, err := readEmbeddedPluginAsset(assets.manifestPath)
			if err != nil {
				return nil, err
			}
			files = append(files, PlannedFile{
				Path:     joinSegments(root, adapter.Setup.ManifestRel),
				Contents: content,
			})
		}
		if assets.mcpPath != "" && len(adapter.Setup.MCPRel) > 0 {
			tmpl, err := readEmbeddedPluginAsset(assets.mcpPath)
			if err != nil {
				return nil, err
			}
			files = append(files, PlannedFile{
				Path:     joinSegments(root, adapter.Setup.MCPRel),
				Contents: RenderMCPConfig(tmpl, input.BinPath, input.BrokerURL, transport, adapter.Setup.MCPSchema),
			})
		}
		if assets.hooksPath != "" && len(adapter.Setup.HooksRel) > 0 {
			tmpl, err := readEmbeddedPluginAsset(assets.hooksPath)
			if err != nil {
				return nil, err
			}
			files = append(files, PlannedFile{
				Path:     joinSegments(root, adapter.Setup.HooksRel),
				Contents: RenderHooksConfig(tmpl, input.BinPath),
			})
		}
		if assets.sidecarPath != "" && len(adapter.Setup.SidecarRel) > 0 {
			tmpl, err := readEmbeddedPluginAsset(assets.sidecarPath)
			if err != nil {
				return nil, err
			}
			files = append(files, PlannedFile{
				Path:     joinSegments(root, adapter.Setup.SidecarRel),
				Contents: RenderSidecarConfig(tmpl, input.BinPath),
			})
		}
		files = append(files, PlannedFile{
			Path:     filepath.Join(root, "skills", "agentelegraph", "SKILL.md"),
			Contents: string(agentelegraph.SkillMD),
		})
		if adapter.Harness == harness.HarnessGrok {
			configPath := GrokConfigPath(input.HomeDir)
			var existingPtr *string
			if raw, ok := existingFiles[configPath]; ok {
				existingPtr = &raw
			}
			contents, err := MergeGrokPluginsEnabledTOML(configPath, existingPtr, "agentelegraph")
			if err != nil {
				return nil, err
			}
			files = append(files, PlannedFile{
				Path:     configPath,
				Contents: contents,
			})
		}

	case harness.SetupLayoutOpenCodeConfig:
		configDir := OpenCodeConfigDir(input.HomeDir, input.XDGConfigHome)
		configPath := filepath.Join(configDir, adapter.Setup.ConfigFileName)
		var existingPtr *string
		if raw, ok := existingFiles[configPath]; ok {
			existingPtr = &raw
		}
		contents, err := MergeOpenCodeMCPConfig(configPath, existingPtr, input.BinPath, input.BrokerURL, transport)
		if err != nil {
			return nil, err
		}
		files = append(files, PlannedFile{
			Path:     configPath,
			Contents: contents,
		})
		if assets.scriptPath != "" && len(adapter.Setup.PluginScriptRel) > 0 {
			script, err := readEmbeddedPluginAsset(assets.scriptPath)
			if err != nil {
				return nil, err
			}
			files = append(files, PlannedFile{
				Path:     joinSegments(configDir, adapter.Setup.PluginScriptRel),
				Contents: script,
			})
		}
		if assets.helperDirPath != "" && len(adapter.Setup.PluginHelpersRel) > 0 {
			helperFiles, err := planEmbeddedDirFiles(
				assets.helperDirPath,
				joinSegments(configDir, adapter.Setup.PluginHelpersRel),
			)
			if err != nil {
				return nil, err
			}
			files = append(files, helperFiles...)
		}
		files = append(files, PlannedFile{
			Path:     filepath.Join(configDir, "skills", "agentelegraph", "SKILL.md"),
			Contents: string(agentelegraph.SkillMD),
		})
	}

	return files, nil
}

func planDesktopJSONSetup(
	spec DesktopJSONClientSpec,
	input SetupPlanInput,
	transport MCPTransportMode,
	existingFiles map[string]string,
) (PlannedFile, error) {
	configPath := spec.ConfigPath(input.HomeDir, input.XDGConfigHome)
	var existingPtr *string
	if raw, ok := existingFiles[configPath]; ok {
		existingPtr = &raw
	}
	effectiveTransport := spec.TransportPolicy.ResolveTransport(transport)
	contents, err := MergeMCPServersJSON(configPath, existingPtr, spec.ServerKey, input.BinPath, input.BrokerURL, effectiveTransport)
	if err != nil {
		return PlannedFile{}, err
	}
	return PlannedFile{
		Path:     configPath,
		Contents: contents,
	}, nil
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

// MergeGrokPluginsEnabledTOML non-destructively ensures pluginName is listed in [plugins].enabled
// inside ~/.grok/config.toml using structured TOML parsing.
func MergeGrokPluginsEnabledTOML(configPath string, existing *string, pluginName string) (string, error) {
	if existing == nil || strings.TrimSpace(*existing) == "" {
		return fmt.Sprintf("[plugins]\nenabled = [%q]\n", pluginName), nil
	}
	raw := *existing
	var root map[string]any
	if err := toml.Unmarshal([]byte(raw), &root); err != nil {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("invalid TOML: %v", err),
		}
	}
	if root == nil {
		root = map[string]any{}
	}

	pluginsRaw, hasPlugins := root["plugins"]
	if !hasPlugins || pluginsRaw == nil {
		sep := "\n"
		if !strings.HasSuffix(raw, "\n") {
			sep = "\n\n"
		}
		return fmt.Sprintf("%s%s[plugins]\nenabled = [%q]\n", raw, sep, pluginName), nil
	}

	pluginsTable, ok := pluginsRaw.(map[string]any)
	if !ok {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: "expected `[plugins]` to be a TOML table",
		}
	}

	var enabled []string
	if enabledRaw, hasEnabled := pluginsTable["enabled"]; hasEnabled && enabledRaw != nil {
		items, ok := enabledRaw.([]any)
		if !ok {
			return "", &SetupError{
				Kind:   SetupErrInvalidExistingConfig,
				Path:   configPath,
				Reason: "expected `[plugins].enabled` to be an array of strings",
			}
		}
		enabled = make([]string, 0, len(items)+1)
		for _, item := range items {
			s, ok := item.(string)
			if !ok {
				return "", &SetupError{
					Kind:   SetupErrInvalidExistingConfig,
					Path:   configPath,
					Reason: "expected `[plugins].enabled` entries to be strings",
				}
			}
			enabled = append(enabled, s)
		}
	}
	if slices.Contains(enabled, pluginName) {
		return raw, nil
	}
	enabled = append(enabled, pluginName)
	pluginsTable["enabled"] = enabled

	encoded, err := toml.Marshal(root)
	if err != nil {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("failed to serialize TOML: %v", err),
		}
	}
	out := string(encoded)
	if !strings.HasSuffix(out, "\n") {
		out += "\n"
	}
	return out, nil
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

// LaunchdPlistPath returns the user launchd plist destination under homeDir.
func LaunchdPlistPath(homeDir string) string {
	return filepath.Join(homeDir, "Library", "LaunchAgents", "io.github.nhooey.agentelegraph.plist")
}

// ShellQuote wraps raw in POSIX single quotes if needed.
func ShellQuote(raw string) string {
	if raw == "" {
		return "''"
	}
	safe := true
	for i := 0; i < len(raw); i++ {
		b := raw[i]
		isSafe := (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') ||
			b == '/' || b == '.' || b == '_' || b == '-' || b == '+' || b == ':' || b == '@' || b == ','
		if !isSafe {
			safe = false
			break
		}
	}
	if safe {
		return raw
	}
	return "'" + strings.ReplaceAll(raw, "'", `'\''`) + "'"
}

func parseExistingJSONObject(configPath, raw string) (map[string]any, error) {
	var parsed any
	if err := json.Unmarshal([]byte(raw), &parsed); err != nil {
		return nil, &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("invalid JSON (JSONC comments or trailing commas are not supported): %v", err),
		}
	}
	obj, ok := parsed.(map[string]any)
	if !ok {
		return nil, &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: "expected a top-level JSON object",
		}
	}
	return obj, nil
}

func mergeJSONObjectSection(configPath string, root map[string]any, sectionKey, entryKey string, entryValue any) (string, error) {
	sectionRaw, exists := root[sectionKey]
	var section map[string]any
	if !exists || sectionRaw == nil {
		section = map[string]any{}
		root[sectionKey] = section
	} else {
		var ok bool
		section, ok = sectionRaw.(map[string]any)
		if !ok {
			return "", &SetupError{
				Kind:   SetupErrInvalidExistingConfig,
				Path:   configPath,
				Reason: fmt.Sprintf("expected `%s` to be a JSON object", sectionKey),
			}
		}
	}
	section[entryKey] = entryValue
	encoded, err := json.MarshalIndent(root, "", "  ")
	if err != nil {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("failed to serialize JSON: %v", err),
		}
	}
	return string(encoded) + "\n", nil
}

// MergeOpenCodeMCPConfig non-destructively merges mcp.agentelegraph into opencode.json.
func MergeOpenCodeMCPConfig(configPath string, existing *string, binPath, brokerURL string, transport MCPTransportMode) (string, error) {
	var root map[string]any
	if existing != nil {
		var err error
		root, err = parseExistingJSONObject(configPath, *existing)
		if err != nil {
			return "", err
		}
	} else {
		root = map[string]any{
			"$schema": "https://opencode.ai/config.json",
		}
	}
	var entry map[string]any
	if transport == MCPTransportDirectHTTP {
		entry = map[string]any{
			"type":    "remote",
			"url":     brokerURL,
			"enabled": true,
		}
	} else {
		cmd := append([]string{binPath}, ProxyArgsForBrokerURL(brokerURL)...)
		entry = map[string]any{
			"type":    "local",
			"command": cmd,
			"enabled": true,
		}
	}
	return mergeJSONObjectSection(configPath, root, "mcp", "agentelegraph", entry)
}

// MergeMCPServersJSON non-destructively merges mcpServers.<serverKey> into a JSON config file.
func MergeMCPServersJSON(configPath string, existing *string, serverKey, binPath, brokerURL string, transport MCPTransportMode) (string, error) {
	var root map[string]any
	if existing != nil {
		var err error
		root, err = parseExistingJSONObject(configPath, *existing)
		if err != nil {
			return "", err
		}
	} else {
		root = map[string]any{}
	}
	var entry map[string]any
	if transport == MCPTransportDirectHTTP {
		entry = map[string]any{
			"type": "http",
			"url":  brokerURL,
		}
	} else {
		entry = map[string]any{
			"command": binPath,
			"args":    ProxyArgsForBrokerURL(brokerURL),
		}
	}
	return mergeJSONObjectSection(configPath, root, "mcpServers", serverKey, entry)
}

// ServeExtraArgs builds extra `agentelegraph serve` CLI args for custom --config, --host, --port, --mcp-path.
func ServeExtraArgs(brokerURL, configPath string) []string {
	var args []string
	if strings.TrimSpace(configPath) != "" {
		args = append(args, "--config", configPath)
	}
	host, port, mcpPath, ok := parseBrokerURL(brokerURL)
	if !ok {
		return args
	}
	if host != defaultBrokerHost {
		args = append(args, "--host", host)
	}
	if port != defaultBrokerPort {
		args = append(args, "--port", strconv.Itoa(int(port)))
	}
	if mcpPath != defaultBrokerMCPPath {
		args = append(args, "--mcp-path", mcpPath)
	}
	return args
}

// ProxyArgsForBrokerURL builds `agentelegraph mcp-proxy` args forwarding only non-default endpoint flags.
func ProxyArgsForBrokerURL(brokerURL string) []string {
	args := []string{"mcp-proxy"}
	host, port, mcpPath, ok := parseBrokerURL(brokerURL)
	if !ok {
		return args
	}
	if host != defaultBrokerHost {
		args = append(args, "--host", host)
	}
	if port != defaultBrokerPort {
		args = append(args, "--port", strconv.Itoa(int(port)))
	}
	if mcpPath != defaultBrokerMCPPath {
		args = append(args, "--mcp-path", mcpPath)
	}
	return args
}

func parseBrokerURL(brokerURL string) (string, uint16, string, bool) {
	rest := brokerURL
	switch {
	case strings.HasPrefix(rest, "http://"):
		rest = strings.TrimPrefix(rest, "http://")
	case strings.HasPrefix(rest, "https://"):
		rest = strings.TrimPrefix(rest, "https://")
	default:
		return "", 0, "", false
	}
	authority := rest
	mcpPath := defaultBrokerMCPPath
	if idx := strings.IndexByte(rest, '/'); idx >= 0 {
		authority = rest[:idx]
		if rest[idx:] != "" {
			mcpPath = rest[idx:]
		}
	}
	if authority == "" {
		return "", 0, "", false
	}
	if strings.HasPrefix(authority, "[") {
		closeIdx := strings.IndexByte(authority, ']')
		if closeIdx < 0 {
			return "", 0, "", false
		}
		host := authority[1:closeIdx]
		tail := authority[closeIdx+1:]
		if tail == "" {
			return host, defaultBrokerPort, mcpPath, true
		}
		if !strings.HasPrefix(tail, ":") {
			return "", 0, "", false
		}
		p, err := strconv.ParseUint(tail[1:], 10, 16)
		if err != nil {
			return "", 0, "", false
		}
		return host, uint16(p), mcpPath, true
	}
	if host, portStr, err := net.SplitHostPort(authority); err == nil {
		p, parseErr := strconv.ParseUint(portStr, 10, 16)
		if parseErr != nil || host == "" {
			return "", 0, "", false
		}
		return host, uint16(p), mcpPath, true
	}
	return authority, defaultBrokerPort, mcpPath, true
}

// RenderMCPConfig renders a harness MCP config JSON template for stdio proxy or direct HTTP.
func RenderMCPConfig(template, binPath, brokerURL string, transport MCPTransportMode, schema harness.McpConfigSchema) string {
	var parsed map[string]any
	if err := json.Unmarshal([]byte(template), &parsed); err != nil {
		return template
	}
	if servers, ok := parsed["mcpServers"].(map[string]any); ok {
		for _, key := range []string{"broker", "agentelegraph"} {
			entry, ok := servers[key].(map[string]any)
			if !ok {
				continue
			}
			switch {
			case (schema == harness.McpConfigSchemaLegacyClaude || schema == harness.McpConfigSchemaAntigravity) && transport == MCPTransportStdioProxy:
				delete(entry, "url")
				delete(entry, "type")
				entry["command"] = binPath
				entry["args"] = ProxyArgsForBrokerURL(brokerURL)
			case schema == harness.McpConfigSchemaLegacyClaude && transport == MCPTransportDirectHTTP:
				delete(entry, "command")
				delete(entry, "args")
				entry["type"] = "http"
				entry["url"] = brokerURL
			case schema == harness.McpConfigSchemaAntigravity && transport == MCPTransportDirectHTTP:
				delete(entry, "command")
				delete(entry, "args")
				delete(entry, "type")
				entry["url"] = brokerURL
			case schema == harness.McpConfigSchemaAgentPluginsV1 && transport == MCPTransportStdioProxy:
				delete(entry, "url")
				entry["type"] = "stdio"
				entry["command"] = binPath
				entry["args"] = ProxyArgsForBrokerURL(brokerURL)
			case schema == harness.McpConfigSchemaAgentPluginsV1 && transport == MCPTransportDirectHTTP:
				delete(entry, "command")
				delete(entry, "args")
				entry["type"] = "streamable-http"
				entry["url"] = brokerURL
			}
		}
	}
	encoded, err := json.MarshalIndent(parsed, "", "  ")
	if err != nil {
		return template
	}
	return string(encoded) + "\n"
}

// RenderHooksConfig rewrites `agentelegraph hook ...` commands (and args-array `command: "agentelegraph"`)
// to the concrete binary path.
func RenderHooksConfig(template, binPath string) string {
	var parsed any
	if err := json.Unmarshal([]byte(template), &parsed); err != nil {
		return template
	}
	quoted := ShellQuote(binPath)
	rewriteHookCommands(parsed, binPath, quoted)
	encoded, err := json.MarshalIndent(parsed, "", "  ")
	if err != nil {
		return template
	}
	return string(encoded) + "\n"
}

func rewriteHookCommands(val any, rawBin, quotedBin string) {
	switch v := val.(type) {
	case map[string]any:
		if cmd, ok := v["command"].(string); ok {
			if rest, hasPrefix := strings.CutPrefix(cmd, "agentelegraph hook"); hasPrefix {
				v["command"] = quotedBin + " hook" + rest
			} else if cmd == "agentelegraph" {
				if _, hasArgs := v["args"]; hasArgs {
					v["command"] = rawBin
				}
			}
		}
		for _, child := range v {
			rewriteHookCommands(child, rawBin, quotedBin)
		}
	case []any:
		for _, item := range v {
			rewriteHookCommands(item, rawBin, quotedBin)
		}
	}
}

// RenderSidecarConfig rewrites `command: "agentelegraph"` in sidecar.json to the concrete binary path.
func RenderSidecarConfig(template, binPath string) string {
	var parsed map[string]any
	if err := json.Unmarshal([]byte(template), &parsed); err != nil {
		return template
	}
	if cmd, ok := parsed["command"].(string); ok && cmd == "agentelegraph" {
		parsed["command"] = binPath
	}
	encoded, err := json.MarshalIndent(parsed, "", "  ")
	if err != nil {
		return template
	}
	return string(encoded) + "\n"
}

func xmlEscape(raw string) string {
	r := strings.NewReplacer(
		"&", "&amp;",
		"<", "&lt;",
		">", "&gt;",
		"\"", "&quot;",
		"'", "&apos;",
	)
	return r.Replace(raw)
}

// RenderLaunchdPlistWithArgs renders nix/modules/launchd-agent.plist.in with concrete binary, log dir, and extra serve args.
func RenderLaunchdPlistWithArgs(binPath, logDir string, extraArgs []string) string {
	base := strings.ReplaceAll(string(agentelegraph.LaunchdPlistIn), "@AGENTELEGRAPH_BIN@", xmlEscape(binPath))
	base = strings.ReplaceAll(base, "@LOG_DIR@", xmlEscape(logDir))
	if len(extraArgs) == 0 {
		return base
	}
	var extra strings.Builder
	for _, arg := range extraArgs {
		extra.WriteString("\n        <string>")
		extra.WriteString(xmlEscape(arg))
		extra.WriteString("</string>")
	}
	return strings.Replace(base, "        <string>serve</string>", "        <string>serve</string>"+extra.String(), 1)
}

// ApplyPlan checks every target and its ancestor directories for /nix/store symlinks and writes files unless dryRun is true.
func ApplyPlan(files []PlannedFile, dryRun bool) error {
	for _, f := range files {
		if err := checkNotNixManaged(f.Path); err != nil {
			return err
		}
	}
	if dryRun {
		return nil
	}
	for _, f := range files {
		if err := client.WriteAtomic(f.Path, []byte(f.Contents)); err != nil {
			return &SetupError{
				Kind:   SetupErrWriteIO,
				Path:   f.Path,
				Reason: err.Error(),
				Cause:  err,
			}
		}
	}
	return nil
}

func checkNotNixManaged(path string) error {
	cur := filepath.Clean(path)
	for {
		info, err := os.Lstat(cur)
		if err == nil && info.Mode()&os.ModeSymlink != 0 {
			if target, readErr := os.Readlink(cur); readErr == nil {
				resolved, _ := filepath.EvalSymlinks(cur)
				if strings.HasPrefix(target, "/nix/store") || strings.HasPrefix(resolved, "/nix/store") {
					return &SetupError{
						Kind:   SetupErrNixManagedPath,
						Path:   cur,
						Target: target,
					}
				}
			}
		}
		parent := filepath.Dir(cur)
		if parent == cur {
			break
		}
		cur = parent
	}
	return nil
}

// DetectInstalledClients detects CLI harnesses on PATH and desktop JSON clients whose config dir exists.
func DetectInstalledClients(pathEnv, homeDir, xdgConfigHome string) []ClientKind {
	var detected []ClientKind
	for _, c := range []ClientKind{ClientAgy, ClientClaude, ClientCodex, ClientGrok, ClientOpenCode} {
		h, ok := c.Harness()
		if !ok {
			continue
		}
		adapter, found := harness.Lookup(h)
		if !found {
			continue
		}
		if findExecutableOnPath(adapter.BinaryName, pathEnv) {
			detected = append(detected, c)
		}
	}
	for _, spec := range desktopJSONClients {
		dir := spec.ResolveConfigDir(homeDir, xdgConfigHome)
		if info, err := os.Stat(dir); err == nil && info.IsDir() {
			detected = append(detected, spec.Client)
		}
	}
	return detected
}

func findExecutableOnPath(binaryName, pathEnv string) bool {
	if binaryName == "" || pathEnv == "" {
		return false
	}
	for _, dir := range filepath.SplitList(pathEnv) {
		if dir == "" {
			continue
		}
		candidate := filepath.Join(dir, binaryName)
		info, err := os.Stat(candidate)
		if err == nil && !info.IsDir() && info.Mode()&0o111 != 0 {
			return true
		}
	}
	return false
}

// Ensure slices import is used cleanly.
var _ = slices.Contains[[]string, string]
