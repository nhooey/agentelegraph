package hooks

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/google/uuid"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
)

const (
	// MaxRegisterTimingAgeMs is the maximum age (5 minutes) for a recorded registration start timestamp.
	MaxRegisterTimingAgeMs int64 = 5 * 60 * 1000

	// EnvRegisterTimingDir overrides the register-timing cache directory.
	EnvRegisterTimingDir = "AGENTELEGRAPH_REGISTER_TIMING_DIR"
)

// RegisterPromptMatch holds parsed fields from a `/agentelegraph register` prompt invocation.
type RegisterPromptMatch struct {
	SessionID string
	Mode      *core.RegisterMode
}

// RegisterTimingRecord is the on-disk JSON record capturing registration start wall-clock time.
type RegisterTimingRecord struct {
	StartedAtMs    int64   `json:"started_at_ms"`
	Workspace      string  `json:"workspace"`
	SessionID      *string `json:"session_id,omitempty"`
	ConversationID *string `json:"conversation_id,omitempty"`
}

// DefaultRegisterTimingDir resolves $AGENTELEGRAPH_REGISTER_TIMING_DIR or $XDG_CACHE_HOME/agentelegraph/register-timing.
func DefaultRegisterTimingDir() string {
	if override := client.ReadNonEmptyEnv(EnvRegisterTimingDir); override != "" {
		return override
	}
	cacheDir := client.AppCacheDir()
	if cacheDir == "" {
		return ""
	}
	return filepath.Join(cacheDir, "register-timing")
}

// NormalizeWorkspace trims whitespace and trailing slashes (preserving "/").
func NormalizeWorkspace(raw string) string {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return ""
	}
	if trimmed == "/" {
		return "/"
	}
	return strings.TrimRight(trimmed, "/")
}

func workspacesMatch(a, b string) bool {
	na := NormalizeWorkspace(a)
	nb := NormalizeWorkspace(b)
	if na == "" || nb == "" {
		return false
	}
	if na == nb {
		return true
	}
	ca, errA := filepath.EvalSymlinks(na)
	cb, errB := filepath.EvalSymlinks(nb)
	return errA == nil && errB == nil && ca == cb
}

// ParseRegisterPrompt checks whether prompt is a `/agentelegraph register` invocation and
// extracts optional `as "<name>"` and mode (`listen`, `on-demand`, `send-only`).
func ParseRegisterPrompt(prompt string) (*RegisterPromptMatch, bool) {
	trimmed := strings.TrimSpace(prompt)
	if !strings.HasPrefix(trimmed, "/") {
		return nil, false
	}
	afterSlash := trimmed[1:]
	cmdEnd := strings.IndexFunc(afterSlash, unicode.IsSpace)
	var slashCmd, trailing string
	if cmdEnd < 0 {
		slashCmd = afterSlash
	} else {
		slashCmd = afterSlash[:cmdEnd]
		trailing = afterSlash[cmdEnd:]
	}
	rest, ok := matchRegisterSlashCommand(slashCmd, trailing)
	if !ok {
		return nil, false
	}
	sid, mode := extractSessionNameAndMode(strings.TrimSpace(rest))
	return &RegisterPromptMatch{SessionID: sid, Mode: mode}, true
}

func isValidPluginNamespace(ns string) bool {
	if ns == "" {
		return false
	}
	for i := 0; i < len(ns); i++ {
		b := ns[i]
		ok := (b >= 'a' && b <= 'z') || (b >= 'A' && b <= 'Z') || (b >= '0' && b <= '9') ||
			b == '-' || b == '_' || b == '.'
		if !ok {
			return false
		}
	}
	return true
}

func stripRegisterKeyword(input string) (string, bool) {
	if len(input) < len("register") || !strings.EqualFold(input[:len("register")], "register") {
		return "", false
	}
	tail := input[len("register"):]
	if tail == "" {
		return "", true
	}
	r, _ := utf8.DecodeRuneInString(tail)
	if unicode.IsSpace(r) {
		return tail, true
	}
	return "", false
}

func matchRegisterSlashCommand(slashCmd, trailing string) (string, bool) {
	parts := strings.Split(slashCmd, ":")
	if len(parts) > 3 {
		return "", false
	}
	switch len(parts) {
	case 1:
		if !strings.EqualFold(parts[0], "agentelegraph") {
			return "", false
		}
		if trailing == "" {
			return "", false
		}
		return stripRegisterKeyword(strings.TrimLeftFunc(trailing, unicode.IsSpace))
	case 2:
		if strings.EqualFold(parts[0], "agentelegraph") && strings.EqualFold(parts[1], "register") {
			return trailing, true
		}
		if isValidPluginNamespace(parts[0]) && strings.EqualFold(parts[1], "agentelegraph") {
			if trailing == "" {
				return "", false
			}
			return stripRegisterKeyword(strings.TrimLeftFunc(trailing, unicode.IsSpace))
		}
		return "", false
	case 3:
		if isValidPluginNamespace(parts[0]) && strings.EqualFold(parts[1], "agentelegraph") && strings.EqualFold(parts[2], "register") {
			return trailing, true
		}
		return "", false
	default:
		return "", false
	}
}

func extractSessionNameAndMode(rest string) (string, *core.RegisterMode) {
	if sid, tail, ok := extractAsSessionNameWithTail(rest); ok {
		return sid, extractLeadingMode(strings.TrimSpace(tail))
	}
	if mode, tail, ok := stripLeadingModeToken(rest); ok {
		sid, _, _ := extractAsSessionNameWithTail(strings.TrimSpace(tail))
		return sid, &mode
	}
	return "", extractLeadingMode(rest)
}

func extractAsSessionNameWithTail(rest string) (string, string, bool) {
	if len(rest) < 2 || !strings.EqualFold(rest[:2], "as") {
		return "", "", false
	}
	afterAs := rest[2:]
	if afterAs == "" {
		return "", "", false
	}
	firstRune := rune(0)
	for _, r := range afterAs {
		firstRune = r
		break
	}
	if !unicode.IsSpace(firstRune) {
		return "", "", false
	}
	val := strings.TrimLeftFunc(afterAs, unicode.IsSpace)
	if strings.HasPrefix(val, "\"") {
		q := val[1:]
		end := strings.IndexByte(q, '"')
		if end < 0 {
			return "", "", false
		}
		name := strings.TrimSpace(q[:end])
		if name == "" {
			return "", "", false
		}
		return name, q[end+1:], true
	}
	if strings.HasPrefix(val, "'") {
		q := val[1:]
		end := strings.IndexByte(q, '\'')
		if end < 0 {
			return "", "", false
		}
		name := strings.TrimSpace(q[:end])
		if name == "" {
			return "", "", false
		}
		return name, q[end+1:], true
	}
	end := strings.IndexFunc(val, unicode.IsSpace)
	var token, tail string
	if end < 0 {
		token = strings.TrimSpace(val)
	} else {
		token = strings.TrimSpace(val[:end])
		tail = val[end:]
	}
	if token == "" {
		return "", "", false
	}
	return token, tail, true
}

func stripLeadingModeToken(input string) (core.RegisterMode, string, bool) {
	trimmed := strings.TrimLeftFunc(input, unicode.IsSpace)
	if trimmed == "" {
		return "", "", false
	}
	end := strings.IndexFunc(trimmed, unicode.IsSpace)
	var token, tail string
	if end < 0 {
		token = trimmed
	} else {
		token = trimmed[:end]
		tail = trimmed[end:]
	}
	mode, err := core.ParseRegisterMode(token)
	if err != nil {
		return "", "", false
	}
	return mode, tail, true
}

func extractLeadingMode(input string) *core.RegisterMode {
	trimmed := strings.TrimLeftFunc(input, unicode.IsSpace)
	if mode, _, ok := stripLeadingModeToken(trimmed); ok {
		return &mode
	}
	if strings.HasPrefix(trimmed, ">") {
		trimmed = strings.TrimLeftFunc(trimmed[1:], unicode.IsSpace)
	}
	if !strings.HasPrefix(trimmed, "(") {
		return nil
	}
	inside := trimmed[1:]
	end := strings.IndexFunc(inside, func(r rune) bool {
		return unicode.IsSpace(r) || r == ';' || r == ')'
	})
	var token string
	if end < 0 {
		token = inside
	} else {
		token = inside[:end]
	}
	mode, err := core.ParseRegisterMode(token)
	if err != nil {
		return nil
	}
	return &mode
}

// RecordRegisterTiming writes a RegisterTimingRecord atomically into timingDir.
func RecordRegisterTiming(timingDir string, record RegisterTimingRecord, dedupeConversation bool) (bool, error) {
	ws := NormalizeWorkspace(record.Workspace)
	if timingDir == "" || ws == "" {
		return false, nil
	}
	if err := os.MkdirAll(timingDir, 0o755); err != nil {
		return false, err
	}
	if dedupeConversation && record.ConversationID != nil && *record.ConversationID != "" {
		if hasUnexpiredConversationRecord(timingDir, *record.ConversationID, ws, record.StartedAtMs) {
			return false, nil
		}
	}
	norm := RegisterTimingRecord{
		StartedAtMs: record.StartedAtMs,
		Workspace:   ws,
	}
	if record.SessionID != nil {
		if clean, ok := client.NonEmptyTrimmed(*record.SessionID); ok {
			norm.SessionID = &clean
		}
	}
	if record.ConversationID != nil {
		if clean, ok := client.NonEmptyTrimmed(*record.ConversationID); ok {
			norm.ConversationID = &clean
		}
	}
	payload, err := json.Marshal(norm)
	if err != nil {
		return false, err
	}
	finalPath := filepath.Join(timingDir, fmt.Sprintf("timing-%d-%s.json", norm.StartedAtMs, strings.ReplaceAll(uuid.NewString(), "-", "")))
	if err := client.WriteAtomic(finalPath, payload); err != nil {
		return false, err
	}
	return true, nil
}

// RecordPromptSubmitTiming records a registration start timestamp when prompt is `/agentelegraph register`.
func RecordPromptSubmitTiming(timingDir, prompt, workspace, conversationID string, nowMs int64, dedupeConversation bool) bool {
	if timingDir == "" {
		return false
	}
	matched, ok := ParseRegisterPrompt(prompt)
	if !ok {
		return false
	}
	ws, ok := client.NonEmptyTrimmed(workspace)
	if !ok {
		return false
	}
	rec := RegisterTimingRecord{
		StartedAtMs: nowMs,
		Workspace:   ws,
	}
	if matched.SessionID != "" {
		sid := matched.SessionID
		rec.SessionID = &sid
	}
	if cid, ok := client.NonEmptyTrimmed(conversationID); ok {
		rec.ConversationID = &cid
	}
	wrote, err := RecordRegisterTiming(timingDir, rec, dedupeConversation)
	return err == nil && wrote
}

func hasUnexpiredConversationRecord(timingDir, conversationID, workspace string, nowMs int64) bool {
	entries, err := os.ReadDir(timingDir)
	if err != nil {
		return false
	}
	for _, entry := range entries {
		if entry.IsDir() || filepath.Ext(entry.Name()) != ".json" {
			continue
		}
		path := filepath.Join(timingDir, entry.Name())
		raw, err := os.ReadFile(path)
		if err != nil {
			continue
		}
		var rec RegisterTimingRecord
		if json.Unmarshal(raw, &rec) != nil {
			continue
		}
		age := nowMs - rec.StartedAtMs
		if age < 0 || age > MaxRegisterTimingAgeMs {
			_ = os.Remove(path)
			continue
		}
		if rec.ConversationID != nil && *rec.ConversationID == conversationID && workspacesMatch(rec.Workspace, workspace) {
			return true
		}
	}
	return false
}

// ConsumeRegisterTiming looks up and atomically consumes a matching recent registration timing record.
func ConsumeRegisterTiming(timingDir, workspace, sessionID string, nowMs int64) (uint64, bool) {
	normWS := NormalizeWorkspace(workspace)
	if timingDir == "" || normWS == "" {
		return 0, false
	}
	entries, err := os.ReadDir(timingDir)
	if err != nil {
		return 0, false
	}
	type candidate struct {
		exact     bool
		startedMs int64
		path      string
	}
	var candidates []candidate
	for _, entry := range entries {
		if entry.IsDir() || filepath.Ext(entry.Name()) != ".json" {
			continue
		}
		path := filepath.Join(timingDir, entry.Name())
		raw, err := os.ReadFile(path)
		if err != nil {
			continue
		}
		var rec RegisterTimingRecord
		if json.Unmarshal(raw, &rec) != nil {
			_ = os.Remove(path)
			continue
		}
		age := nowMs - rec.StartedAtMs
		if age > MaxRegisterTimingAgeMs {
			_ = os.Remove(path)
			continue
		}
		if age < 0 || !workspacesMatch(rec.Workspace, normWS) {
			continue
		}
		exact := false
		if rec.SessionID != nil {
			if *rec.SessionID != sessionID {
				continue
			}
			exact = true
		}
		candidates = append(candidates, candidate{exact: exact, startedMs: rec.StartedAtMs, path: path})
	}
	sort.Slice(candidates, func(i, j int) bool {
		if candidates[i].exact != candidates[j].exact {
			return candidates[i].exact
		}
		return candidates[i].startedMs > candidates[j].startedMs
	})
	for _, c := range candidates {
		if os.Remove(c.path) == nil {
			elapsed := max(nowMs-c.startedMs, 0)
			return uint64(elapsed), true
		}
	}
	return 0, false
}
