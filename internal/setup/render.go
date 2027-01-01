package setup

import (
	"encoding/json"
	"net"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/nhooey/agentelegraph"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	defaultBrokerHost    = "127.0.0.1"
	defaultBrokerPort    = uint16(7337)
	defaultBrokerMCPPath = "/mcp"
)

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

// LaunchdPlistPath returns the user launchd plist destination under homeDir.
func LaunchdPlistPath(homeDir string) string {
	return filepath.Join(homeDir, "Library", "LaunchAgents", "io.github.nhooey.agentelegraph.plist")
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
