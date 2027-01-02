// Package setup implements the non-Nix installer (`agentelegraph setup`) embedding
// tracked plugin manifests, MCP configs, hooks, sidecars, shared skill, and launchd plist.
package setup

import (
	"fmt"
	"io/fs"
	"path/filepath"
	"strings"

	"github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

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
		manifestPath: "plugins/codex/plugin.json",
		mcpPath:      "plugins/codex/mcp.json",
		hooksPath:    "plugins/codex/hooks/hooks.json",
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
