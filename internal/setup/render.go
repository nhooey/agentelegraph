package setup

import (
	"bytes"
	"encoding/json"
	"encoding/xml"
	"net"
	"path/filepath"
	"strconv"
	"strings"
	"text/template"

	"github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	defaultBrokerHost    = "127.0.0.1"
	defaultBrokerPort    = uint16(7337)
	defaultBrokerMCPPath = "/mcp"
)

var launchdPlistTemplate = template.Must(
	template.New("launchd-agent.plist").
		Funcs(template.FuncMap{"xmlEscape": xmlEscapeText}).
		Parse(string(agentelegraph.LaunchdPlistIn)),
)

type launchdPlistData struct {
	ProgramArguments []string
	StdoutPath       string
	StderrPath       string
}

func xmlEscapeText(raw string) (string, error) {
	var buf bytes.Buffer
	if err := xml.EscapeText(&buf, []byte(raw)); err != nil {
		return "", err
	}
	return buf.String(), nil
}

// EndpointExtraArgs builds CLI flags forwarding non-empty --config and non-default endpoint settings.
func EndpointExtraArgs(brokerURL, configPath string, includeMCPPath bool) []string {
	var args []string
	if trimmed := strings.TrimSpace(configPath); trimmed != "" {
		args = append(args, "--config", trimmed)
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
	if includeMCPPath && mcpPath != defaultBrokerMCPPath {
		args = append(args, "--mcp-path", mcpPath)
	}
	return args
}

// ServeExtraArgs builds extra `agentelegraph serve` CLI args for custom --config, --host, --port, --mcp-path.
func ServeExtraArgs(brokerURL, configPath string) []string {
	return EndpointExtraArgs(brokerURL, configPath, true)
}

// ProxyArgs builds `agentelegraph mcp-proxy` args forwarding --config and non-default endpoint flags.
func ProxyArgs(brokerURL, configPath string) []string {
	return append([]string{"mcp-proxy"}, EndpointExtraArgs(brokerURL, configPath, true)...)
}

// ProxyArgsForBrokerURL builds `agentelegraph mcp-proxy` args forwarding only non-default endpoint flags.
func ProxyArgsForBrokerURL(brokerURL string) []string {
	return ProxyArgs(brokerURL, "")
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

// RenderMCPConfig renders a harness MCP config JSON template for stdio proxy or direct HTTP,
// forwarding --config and non-default endpoint flags on stdio proxy commands.
func RenderMCPConfig(templateJSON, binPath, brokerURL, configPath string, transport MCPTransportMode, schema harness.McpConfigSchema) string {
	var parsed map[string]any
	if err := json.Unmarshal([]byte(templateJSON), &parsed); err != nil {
		return templateJSON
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
				entry["args"] = ProxyArgs(brokerURL, configPath)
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
				entry["args"] = ProxyArgs(brokerURL, configPath)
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
		return templateJSON
	}
	return string(encoded) + "\n"
}

// RenderHooksConfig rewrites `agentelegraph hook ...` commands (and args-array `command: "agentelegraph"`)
// to the concrete binary path.
func RenderHooksConfig(templateJSON, binPath string) string {
	var parsed any
	if err := json.Unmarshal([]byte(templateJSON), &parsed); err != nil {
		return templateJSON
	}
	quoted := core.ShellQuote(binPath)
	rewriteHookCommands(parsed, binPath, quoted)
	encoded, err := json.MarshalIndent(parsed, "", "  ")
	if err != nil {
		return templateJSON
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

// RenderSidecarConfig rewrites `command: "agentelegraph"` in sidecar.json to the concrete binary path
// and forwards --config and non-default endpoint flags onto its args array.
func RenderSidecarConfig(templateJSON, binPath, brokerURL, configPath string) string {
	var parsed map[string]any
	if err := json.Unmarshal([]byte(templateJSON), &parsed); err != nil {
		return templateJSON
	}
	if cmd, ok := parsed["command"].(string); ok && cmd == "agentelegraph" {
		parsed["command"] = binPath
		if extra := EndpointExtraArgs(brokerURL, configPath, false); len(extra) > 0 {
			if rawArgs, ok := parsed["args"].([]any); ok {
				args := make([]any, len(rawArgs), len(rawArgs)+len(extra))
				copy(args, rawArgs)
				for _, a := range extra {
					args = append(args, a)
				}
				parsed["args"] = args
			}
		}
	}
	encoded, err := json.MarshalIndent(parsed, "", "  ")
	if err != nil {
		return templateJSON
	}
	return string(encoded) + "\n"
}

// LaunchdPlistPath returns the user launchd plist destination under homeDir.
func LaunchdPlistPath(homeDir string) string {
	return filepath.Join(homeDir, "Library", "LaunchAgents", "io.github.nhooey.agentelegraph.plist")
}

// RenderLaunchdPlistWithArgs renders nix/modules/launchd-agent.plist.in via encoding/xml and text/template
// with concrete binary, log dir, and extra serve args.
func RenderLaunchdPlistWithArgs(binPath, logDir string, extraArgs []string) string {
	programArgs := make([]string, 0, 2+len(extraArgs))
	programArgs = append(programArgs, binPath, "serve")
	programArgs = append(programArgs, extraArgs...)

	data := launchdPlistData{
		ProgramArguments: programArgs,
		StdoutPath:       filepath.Join(logDir, "agentelegraph.stdout.log"),
		StderrPath:       filepath.Join(logDir, "agentelegraph.stderr.log"),
	}
	var buf bytes.Buffer
	if err := launchdPlistTemplate.Execute(&buf, data); err != nil {
		return ""
	}
	return buf.String()
}
