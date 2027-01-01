package protocol

import (
	"fmt"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/nhooey/agentelegraph/internal/core/display"
)

const (
	// JSONSchemaDraft202012 is the canonical Draft 2020-12 $schema URI preserved on every tool.
	JSONSchemaDraft202012 = "https://json-schema.org/draft/2020-12/schema"

	// MaxMCPCatalogBytes is the hard ceiling on the serialized 6-tool MCP catalog.
	MaxMCPCatalogBytes = 4_900
)

// Per-tool serialized byte caps matching src/protocol/mcp/tests.rs.
var MCPToolByteCaps = map[string]int{
	"register": 715,
	"query":    1_600,
	"send":     1_280,
	"revoke":   360,
	"wait":     540,
	"ack":      480,
}

func propString() map[string]any {
	return map[string]any{"type": "string"}
}

func propStringDesc(desc string) map[string]any {
	return map[string]any{"description": desc, "type": "string"}
}

func propInt() map[string]any {
	return map[string]any{"type": "integer"}
}

func propIntDesc(desc string) map[string]any {
	return map[string]any{"description": desc, "type": "integer"}
}

func propBool() map[string]any {
	return map[string]any{"type": "boolean"}
}

func propStringArray() map[string]any {
	return map[string]any{
		"items": map[string]any{"type": "string"},
		"type":  "array",
	}
}

func propStringArrayDesc(desc string) map[string]any {
	return map[string]any{
		"description": desc,
		"items":       map[string]any{"type": "string"},
		"type":        "array",
	}
}

func propStringMap() map[string]any {
	return map[string]any{
		"additionalProperties": map[string]any{"type": "string"},
		"type":                 "object",
	}
}

func flatRootSchema(properties map[string]any, required []string) map[string]any {
	schema := map[string]any{
		"$schema":    JSONSchemaDraft202012,
		"properties": properties,
		"type":       "object",
	}
	if len(required) > 0 {
		schema["required"] = required
	}
	return schema
}

// ToolDefinitions builds the six compact MCP Tool definitions (`register`, `query`, `send`,
// `revoke`, `wait`, `ack`) with explicit flat Draft 2020-12 InputSchema objects containing zero
// `$defs`, `$ref`, `oneOf`, `anyOf`, `default`, `format`, `minimum`, `title`, or
// `additionalProperties: false`, registered via low-level (*mcp.Server).AddTool.
func ToolDefinitions(fmtCfg display.DisplayFormat) []*mcp.Tool {
	return []*mcp.Tool{
		{
			Name: "register",
			Description: fmt.Sprintf(
				"toolSummary: `%s agentelegraph: Registering \"<session_id>\" (mode=\"<mode>\", vendor=\"<vendor>\")`",
				fmtCfg.RegisterPrefix,
			),
			InputSchema: flatRootSchema(
				map[string]any{
					"conversation_id":         propString(),
					"description":             propString(),
					"include_recent_messages": propInt(),
					"metadata":                propStringMap(),
					"mode":                    propStringDesc("listen|on-demand|send-only"),
					"session_id":              propString(),
					"session_secret":          propString(),
					"supports_claude_channel": propBool(),
					"vendor":                  propString(),
					"workspace":               propString(),
				},
				[]string{"vendor", "workspace"},
			),
		},
		{
			Name: "query",
			Description: fmt.Sprintf(
				"sessions|messages|threads|summary. toolSummary: `%s agentelegraph: Querying \"<view>\"`",
				fmtCfg.SessionsPrefix,
			),
			InputSchema: flatRootSchema(
				map[string]any{
					"ack_expired":              propBool(),
					"ack_state":                propStringArray(),
					"caller_session":           propString(),
					"conversation_id":          propString(),
					"created_after_ms":         propInt(),
					"created_before_ms":        propInt(),
					"delivered_after_ms":       propInt(),
					"delivered_before_ms":      propInt(),
					"exclude_self":             propBool(),
					"exclude_sessions":         propStringArray(),
					"from_session":             propString(),
					"group_by":                 propString(),
					"include_archive":          propBool(),
					"include_body":             propBool(),
					"last_seen_within_seconds": propInt(),
					"limit":                    propInt(),
					"max_age_seconds":          propInt(),
					"min_age_seconds":          propInt(),
					"mode":                     propStringArray(),
					"peer":                     propString(),
					"recipient_status":         propStringArray(),
					"sender_status":            propStringArray(),
					"session_id":               propString(),
					"session_secret":           propString(),
					"since_id":                 propInt(),
					"sort":                     propString(),
					"state":                    propStringArrayDesc("pending|delivered|revoked"),
					"status":                   propStringArray(),
					"thread_id":                propString(),
					"to_session":               propString(),
					"ttl_seconds":              propInt(),
					"vendor":                   propStringArray(),
					"view":                     propString(),
					"workspace":                propString(),
				},
				nil,
			),
		},
		{
			Name: "send",
			Description: fmt.Sprintf(
				"to_session|to_filter. toolSummary: `%s agentelegraph: Sending to \"<to_session>\" (thread=\"<thread_id>\")`",
				fmtCfg.OutboundPrefix,
			),
			InputSchema: flatRootSchema(
				map[string]any{
					"ack_timeout_seconds":            propInt(),
					"body":                           propString(),
					"dry_run":                        propBool(),
					"from_session":                   propString(),
					"idempotency_key":                propString(),
					"max_recipients":                 propInt(),
					"metadata":                       propStringMap(),
					"min_recipients":                 propInt(),
					"notify_if_unread_after_seconds": propIntDesc("Unread alert secs (0=off)"),
					"require_ack":                    propBool(),
					"session_secret":                 propString(),
					"thread_id":                      propString(),
					"to_filter": map[string]any{
						"properties": map[string]any{
							"conversation_id":  propString(),
							"exclude_self":     propBool(),
							"exclude_sessions": propStringArray(),
							"mode":             propStringArray(),
							"session_id":       propString(),
							"status":           propStringArray(),
							"ttl_seconds":      propInt(),
							"vendor":           propStringArray(),
							"workspace":        propString(),
						},
						"type": "object",
					},
					"to_session":         propString(),
					"wait_reply_seconds": propInt(),
				},
				[]string{"body"},
			),
		},
		{
			Name:        "revoke",
			Description: "toolSummary: `↩️ ❯ agentelegraph: Revoking message \"<message_id>\"`",
			InputSchema: flatRootSchema(
				map[string]any{
					"from_session":   propString(),
					"message_id":     propInt(),
					"session_secret": propString(),
				},
				[]string{"message_id"},
			),
		},
		{
			Name: "wait",
			Description: fmt.Sprintf(
				"0=drain,>0=wait,-1=block. toolSummary: `%s agentelegraph: Listening as \"<session_id>\"` / `%s agentelegraph: Checking inbox for \"<session_id>\"`",
				fmtCfg.RegisterPrefix,
				fmtCfg.InboundPrefix,
			),
			InputSchema: flatRootSchema(
				map[string]any{
					"description":     propString(),
					"mode":            propString(),
					"session_id":      propString(),
					"session_secret":  propString(),
					"timeout_seconds": propInt(),
					"vendor":          propString(),
					"workspace":       propString(),
				},
				nil,
			),
		},
		{
			Name:        "ack",
			Description: "toolSummary: `✅ ❯ agentelegraph: Acknowledging message \"<message_id>\" (\"<status>\")`",
			InputSchema: flatRootSchema(
				map[string]any{
					"message_id":     propInt(),
					"note":           propString(),
					"session_id":     propString(),
					"session_secret": propString(),
					"status":         propStringDesc("accepted|started|finished|failed"),
				},
				[]string{"message_id", "status"},
			),
		},
	}
}
