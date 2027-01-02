package setup

import (
	"bytes"
	"encoding/json"
	"fmt"
	"slices"
	"strings"

	toml "github.com/pelletier/go-toml/v2"
	"github.com/pelletier/go-toml/v2/unstable"
)

func detectTOMLLineEnding(raw string) string {
	if strings.Contains(raw, "\r\n") {
		return "\r\n"
	}
	return "\n"
}

// quoteTOMLBasicString formats s as a valid TOML 1.0 basic string literal.
func quoteTOMLBasicString(s string) string {
	var b strings.Builder
	b.Grow(len(s) + 2)
	b.WriteByte('"')
	for _, r := range s {
		switch r {
		case '\\':
			b.WriteString(`\\`)
		case '"':
			b.WriteString(`\"`)
		case '\b':
			b.WriteString(`\b`)
		case '\t':
			b.WriteString(`\t`)
		case '\n':
			b.WriteString(`\n`)
		case '\f':
			b.WriteString(`\f`)
		case '\r':
			b.WriteString(`\r`)
		default:
			if r < 0x20 || r == 0x7f {
				fmt.Fprintf(&b, `\u%04X`, r)
			} else {
				b.WriteRune(r)
			}
		}
	}
	b.WriteByte('"')
	return b.String()
}

func tomlKeyParts(it unstable.Iterator) []string {
	var parts []string
	for it.Next() {
		parts = append(parts, string(it.Node().Data))
	}
	return parts
}

func tomlLastKeyEnd(it unstable.Iterator) int {
	end := -1
	for it.Next() {
		r := it.Node().Raw
		end = int(r.Offset + r.Length)
	}
	return end
}

func tomlLineEndAfterOffset(data []byte, offset int) int {
	if offset >= len(data) {
		return len(data)
	}
	if nl := bytes.IndexByte(data[offset:], '\n'); nl >= 0 {
		return offset + nl + 1
	}
	return len(data)
}

func tomlLineEndAfterTableHeader(data []byte, expr *unstable.Node) int {
	endKey := tomlLastKeyEnd(expr.Key())
	if endKey < 0 || endKey > len(data) {
		return len(data)
	}
	closeRel := bytes.IndexByte(data[endKey:], ']')
	if closeRel < 0 {
		return tomlLineEndAfterOffset(data, endKey)
	}
	return tomlLineEndAfterOffset(data, endKey+closeRel+1)
}

func tomlLineStartAndIndent(raw string, pos int) (int, string) {
	lineStart := strings.LastIndexByte(raw[:pos], '\n') + 1
	i := lineStart
	for i < pos && (raw[i] == ' ' || raw[i] == '\t') {
		i++
	}
	return lineStart, raw[lineStart:i]
}

func tomlHasCommaAfter(raw string, start, end int) bool {
	i := start
	for i < end {
		switch raw[i] {
		case ' ', '\t', '\r', '\n':
			i++
		case '#':
			nl := strings.IndexByte(raw[i:end], '\n')
			if nl < 0 {
				return false
			}
			i += nl + 1
		case ',':
			return true
		default:
			return false
		}
	}
	return false
}

func spliceTOMLStringArray(raw string, kv *unstable.Node, pluginName, eol string) (string, bool) {
	valNode := kv.Value()
	if valNode == nil || valNode.Kind != unstable.Array {
		return "", false
	}
	kvEnd := int(kv.Raw.Offset + kv.Raw.Length)
	lastKeyEnd := tomlLastKeyEnd(kv.Key())
	if lastKeyEnd < 0 || kvEnd > len(raw) || kvEnd <= lastKeyEnd {
		return "", false
	}
	relOpen := strings.IndexByte(raw[lastKeyEnd:kvEnd], '[')
	if relOpen < 0 {
		return "", false
	}
	valStart := lastKeyEnd + relOpen
	if raw[kvEnd-1] != ']' {
		return "", false
	}

	elemCount := 0
	lastElemStart := -1
	lastElemEnd := -1
	hasInnerComment := false
	for it := valNode.Children(); it.Next(); {
		child := it.Node()
		if child.Kind == unstable.Comment {
			hasInnerComment = true
			continue
		}
		elemCount++
		lastElemStart = int(child.Raw.Offset)
		lastElemEnd = int(child.Raw.Offset + child.Raw.Length)
	}

	quotedPlugin := quoteTOMLBasicString(pluginName)
	closePos := kvEnd - 1
	arrayRaw := raw[valStart:kvEnd]
	isMultiline := strings.Contains(arrayRaw, "\n")

	if elemCount == 0 {
		if !isMultiline && !hasInnerComment {
			return raw[:valStart] + "[" + quotedPlugin + "]" + raw[kvEnd:], true
		}
		lineStart, closeIndent := tomlLineStartAndIndent(raw, closePos)
		if lineStart+len(closeIndent) == closePos {
			return raw[:lineStart] + closeIndent + "  " + quotedPlugin + "," + eol + raw[lineStart:], true
		}
		return raw[:closePos] + eol + "  " + quotedPlugin + "," + eol + raw[closePos:], true
	}

	if !isMultiline {
		return raw[:lastElemEnd] + ", " + quotedPlugin + raw[closePos:], true
	}

	_, elemIndent := tomlLineStartAndIndent(raw, lastElemStart)
	hasComma := tomlHasCommaAfter(raw, lastElemEnd, closePos)
	closeLineStart, closeIndent := tomlLineStartAndIndent(raw, closePos)
	insertAt := closePos
	insertText := eol + elemIndent + quotedPlugin + "," + eol
	if closeLineStart+len(closeIndent) == closePos {
		insertAt = closeLineStart
		insertText = elemIndent + quotedPlugin + "," + eol
	}
	if !hasComma {
		return raw[:lastElemEnd] + "," + raw[lastElemEnd:insertAt] + insertText + raw[insertAt:], true
	}
	return raw[:insertAt] + insertText + raw[insertAt:], true
}

func spliceTOMLInlineTableEnabled(raw string, kv *unstable.Node, pluginName, eol string) (string, bool) {
	valNode := kv.Value()
	if valNode == nil || valNode.Kind != unstable.InlineTable {
		return "", false
	}
	kvEnd := int(kv.Raw.Offset + kv.Raw.Length)
	if kvEnd <= 0 || kvEnd > len(raw) || raw[kvEnd-1] != '}' {
		return "", false
	}
	closePos := kvEnd - 1
	entryCount := 0
	lastEntryEnd := -1
	for it := valNode.Children(); it.Next(); {
		child := it.Node()
		if child.Kind == unstable.Comment {
			continue
		}
		entryCount++
		lastEntryEnd = int(child.Raw.Offset + child.Raw.Length)
	}
	assignment := "enabled = [" + quoteTOMLBasicString(pluginName) + "]"
	if entryCount == 0 {
		openPos := int(valNode.Raw.Offset)
		if strings.Contains(raw[openPos:closePos], "\n") {
			lineStart, closeIndent := tomlLineStartAndIndent(raw, closePos)
			if lineStart+len(closeIndent) == closePos {
				return raw[:lineStart] + closeIndent + "  " + assignment + eol + raw[lineStart:], true
			}
			return raw[:closePos] + eol + "  " + assignment + eol + raw[closePos:], true
		}
		return raw[:openPos+1] + " " + assignment + " " + raw[closePos:], true
	}
	if tomlHasCommaAfter(raw, lastEntryEnd, closePos) {
		return raw[:closePos] + " " + assignment + " " + raw[closePos:], true
	}
	return raw[:lastEntryEnd] + ", " + assignment + raw[lastEntryEnd:], true
}

func insertTOMLLineAt(raw string, offset int, line, eol string) string {
	prefix := ""
	if offset > 0 && raw[offset-1] != '\n' {
		prefix = eol
	}
	return raw[:offset] + prefix + line + eol + raw[offset:]
}

func extractGrokEnabledPlugins(configPath, raw string) ([]string, error) {
	var root map[string]any
	if err := toml.Unmarshal([]byte(raw), &root); err != nil {
		return nil, &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("invalid TOML: %v", err),
		}
	}
	if root == nil {
		return nil, nil
	}
	pluginsRaw, hasPlugins := root["plugins"]
	if !hasPlugins || pluginsRaw == nil {
		return nil, nil
	}
	pluginsTable, ok := pluginsRaw.(map[string]any)
	if !ok {
		return nil, &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: "expected `[plugins]` to be a TOML table",
		}
	}
	enabledRaw, hasEnabled := pluginsTable["enabled"]
	if !hasEnabled || enabledRaw == nil {
		return nil, nil
	}
	items, ok := enabledRaw.([]any)
	if !ok {
		return nil, &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: "expected `[plugins].enabled` to be an array of strings",
		}
	}
	enabled := make([]string, 0, len(items))
	for _, item := range items {
		s, ok := item.(string)
		if !ok {
			return nil, &SetupError{
				Kind:   SetupErrInvalidExistingConfig,
				Path:   configPath,
				Reason: "expected `[plugins].enabled` entries to be strings",
			}
		}
		enabled = append(enabled, s)
	}
	return enabled, nil
}

// MergeGrokPluginsEnabledTOML non-destructively ensures pluginName is listed in [plugins].enabled
// inside ~/.grok/config.toml using go-toml unstable.Parser byte ranges so user comments,
// inline comments, formatting, and surrounding tables are preserved verbatim.
func MergeGrokPluginsEnabledTOML(configPath string, existing *string, pluginName string) (string, error) {
	if existing == nil || strings.TrimSpace(*existing) == "" {
		return fmt.Sprintf("[plugins]\nenabled = [%s]\n", quoteTOMLBasicString(pluginName)), nil
	}
	raw := *existing
	enabled, err := extractGrokEnabledPlugins(configPath, raw)
	if err != nil {
		return "", err
	}
	if slices.Contains(enabled, pluginName) {
		return raw, nil
	}

	eol := detectTOMLLineEnding(raw)
	data := []byte(raw)
	var parser unstable.Parser
	parser.KeepComments = true
	parser.Reset(data)

	var (
		currentTable           []string
		splicedEnabled         string
		hasSplicedEnabled      bool
		splicedInlineTable     string
		hasSplicedInlineTable  bool
		hasPluginsTable        bool
		pluginsInsertOffset    int
		hasDottedPlugins       bool
		dottedPluginsInsertPos int
	)

	for parser.NextExpression() {
		expr := parser.Expression()
		switch expr.Kind {
		case unstable.Table:
			currentTable = tomlKeyParts(expr.Key())
			if slices.Equal(currentTable, []string{"plugins"}) {
				hasPluginsTable = true
				pluginsInsertOffset = tomlLineEndAfterTableHeader(data, expr)
			}
		case unstable.ArrayTable:
			currentTable = tomlKeyParts(expr.Key())
		case unstable.KeyValue:
			keyParts := tomlKeyParts(expr.Key())
			fullKey := make([]string, 0, len(currentTable)+len(keyParts))
			fullKey = append(fullKey, currentTable...)
			fullKey = append(fullKey, keyParts...)

			if slices.Equal(currentTable, []string{"plugins"}) {
				pluginsInsertOffset = tomlLineEndAfterOffset(data, int(expr.Raw.Offset+expr.Raw.Length))
			}

			switch {
			case slices.Equal(fullKey, []string{"plugins", "enabled"}):
				if out, ok := spliceTOMLStringArray(raw, expr, pluginName, eol); ok {
					splicedEnabled = out
					hasSplicedEnabled = true
				}
			case slices.Equal(fullKey, []string{"plugins"}) && expr.Value().Kind == unstable.InlineTable:
				for it := expr.Value().Children(); it.Next(); {
					child := it.Node()
					if child.Kind == unstable.KeyValue && slices.Equal(tomlKeyParts(child.Key()), []string{"enabled"}) {
						if out, ok := spliceTOMLStringArray(raw, child, pluginName, eol); ok {
							splicedEnabled = out
							hasSplicedEnabled = true
						}
					}
				}
				if !hasSplicedEnabled {
					if out, ok := spliceTOMLInlineTableEnabled(raw, expr, pluginName, eol); ok {
						splicedInlineTable = out
						hasSplicedInlineTable = true
					}
				}
			case len(currentTable) == 0 && len(fullKey) > 1 && fullKey[0] == "plugins":
				hasDottedPlugins = true
				dottedPluginsInsertPos = tomlLineEndAfterOffset(data, int(expr.Raw.Offset+expr.Raw.Length))
			}
		}
	}
	if parseErr := parser.Error(); parseErr != nil {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("invalid TOML: %v", parseErr),
		}
	}

	var merged string
	switch {
	case hasSplicedEnabled:
		merged = splicedEnabled
	case hasSplicedInlineTable:
		merged = splicedInlineTable
	case hasPluginsTable:
		merged = insertTOMLLineAt(raw, pluginsInsertOffset, "enabled = ["+quoteTOMLBasicString(pluginName)+"]", eol)
	case hasDottedPlugins:
		merged = insertTOMLLineAt(raw, dottedPluginsInsertPos, "plugins.enabled = ["+quoteTOMLBasicString(pluginName)+"]", eol)
	default:
		sep := eol
		if !strings.HasSuffix(raw, "\n") {
			sep = eol + eol
		}
		merged = fmt.Sprintf("%s%s[plugins]%senabled = [%s]%s", raw, sep, eol, quoteTOMLBasicString(pluginName), eol)
	}

	verifiedEnabled, verifyErr := extractGrokEnabledPlugins(configPath, merged)
	if verifyErr != nil || !slices.Contains(verifiedEnabled, pluginName) {
		return "", &SetupError{
			Kind:   SetupErrInvalidExistingConfig,
			Path:   configPath,
			Reason: fmt.Sprintf("TOML round-trip verification failed after merge: %v", verifyErr),
		}
	}
	return merged, nil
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
func MergeOpenCodeMCPConfig(configPath string, existing *string, binPath, brokerURL, userConfigPath string, transport MCPTransportMode) (string, error) {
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
		cmd := append([]string{binPath}, ProxyArgs(brokerURL, userConfigPath)...)
		entry = map[string]any{
			"type":    "local",
			"command": cmd,
			"enabled": true,
		}
	}
	return mergeJSONObjectSection(configPath, root, "mcp", "agentelegraph", entry)
}

// MergeMCPServersJSON non-destructively merges mcpServers.<serverKey> into a JSON config file.
func MergeMCPServersJSON(configPath string, existing *string, serverKey, binPath, brokerURL, userConfigPath string, transport MCPTransportMode) (string, error) {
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
			"args":    ProxyArgs(brokerURL, userConfigPath),
		}
	}
	return mergeJSONObjectSection(configPath, root, "mcpServers", serverKey, entry)
}
