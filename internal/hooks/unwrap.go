package hooks

import "encoding/json"

// MaxToolResponseUnwrapDepth is the maximum recursion depth for unwrapping nested MCP tool-response envelopes.
const MaxToolResponseUnwrapDepth = 6

var toolResponseWrapperKeys = []string{
	"structuredContent",
	"structured_content",
	"content",
	"result",
	"output",
	"toolOutput",
	"tool_output",
	"toolResponse",
	"tool_response",
	"toolResult",
	"tool_result",
	"response",
	"data",
	"payload",
	"text",
	"value",
	"body",
}

// UnwrapToolResponseJSONMatching recursively unwraps an MCP tool-response JSON value
// until a JSON object satisfying matches is found, bounded by MaxToolResponseUnwrapDepth.
func UnwrapToolResponseJSONMatching(value any, matches func(map[string]any) bool) map[string]any {
	return unwrapToolResponseAtDepth(value, matches, 0)
}

func unwrapToolResponseAtDepth(value any, matches func(map[string]any) bool, depth int) map[string]any {
	if depth > MaxToolResponseUnwrapDepth || value == nil {
		return nil
	}
	switch v := value.(type) {
	case map[string]any:
		if matches(v) {
			return v
		}
		for _, key := range toolResponseWrapperKeys {
			if inner, ok := v[key]; ok {
				if found := unwrapToolResponseAtDepth(inner, matches, depth+1); found != nil {
					return found
				}
			}
		}
		return nil
	case []any:
		for _, item := range v {
			if found := unwrapToolResponseAtDepth(item, matches, depth+1); found != nil {
				return found
			}
		}
		return nil
	case string:
		var parsed any
		if err := json.Unmarshal([]byte(v), &parsed); err != nil {
			return nil
		}
		return unwrapToolResponseAtDepth(parsed, matches, depth+1)
	default:
		return nil
	}
}
