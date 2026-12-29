package hooks

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"unicode"

	"github.com/google/uuid"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	// EnvAntigravityLSVersion carries the running Antigravity CLI version when exported by agy.
	EnvAntigravityLSVersion = "ANTIGRAVITY_LS_VERSION"

	// EnvAntigravityAppDataDir carries Antigravity's app data directory when set.
	EnvAntigravityAppDataDir = "ANTIGRAVITY_APP_DATA_DIR"

	// PreInvocationDedupeWindowMs bounds duplicate PreInvocation handling within the same turn.
	PreInvocationDedupeWindowMs int64 = 15_000

	displayQueueSubdir  = "display"
	surfaceStateSubdir  = "surfaces"
	maxSurfacePrefixLen = 64
)

// DefaultAntigravityStateDir returns $XDG_STATE_HOME/agentelegraph/antigravity.
func DefaultAntigravityStateDir() string {
	return client.DefaultHarnessStateDir(harness.HarnessAntigravity)
}

// SurfaceKey identifies a multiplexer surface persisted as "tmux:<pane>".
type SurfaceKey struct {
	TmuxPane string
}

// ParseSurfaceKey parses a canonical "tmux:<pane>" string.
func ParseSurfaceKey(raw string) (*SurfaceKey, bool) {
	trimmed, ok := client.NonEmptyTrimmed(raw)
	if !ok {
		return nil, false
	}
	if pane, hasPrefix := strings.CutPrefix(trimmed, "tmux:"); hasPrefix {
		if clean, ok := client.NonEmptyTrimmed(pane); ok {
			return &SurfaceKey{TmuxPane: clean}, true
		}
	}
	return nil, false
}

// WireString returns the canonical wire string "tmux:<pane>".
func (k SurfaceKey) WireString() string {
	return "tmux:" + k.TmuxPane
}

// ToMetadata returns a single-entry safe session metadata map for this surface key.
func (k SurfaceKey) ToMetadata() map[string]string {
	if k.TmuxPane == "" {
		return map[string]string{}
	}
	return map[string]string{"tmux_pane": k.TmuxPane}
}

// ResolveSurfaceKeyWith resolves the active multiplexer surface key via an injectable lookup.
func ResolveSurfaceKeyWith(lookup func(string) (string, bool)) *SurfaceKey {
	if pane, ok := lookup(client.EnvTmuxPane); ok {
		if clean, ok := client.NonEmptyTrimmed(pane); ok {
			return &SurfaceKey{TmuxPane: clean}
		}
	}
	return nil
}

// ResolveSurfaceKeyFromEnv resolves the active multiplexer surface key from process env.
func ResolveSurfaceKeyFromEnv() *SurfaceKey {
	return ResolveSurfaceKeyWith(os.LookupEnv)
}

// AntigravityConversationState is persisted under $XDG_STATE_HOME/agentelegraph/antigravity/<conv_id>.json.
type AntigravityConversationState struct {
	ConversationID  string  `json:"conversation_id"`
	Title           *string `json:"title,omitempty"`
	SessionID       *string `json:"session_id,omitempty"`
	SessionSecret   *string `json:"session_secret,omitempty"`
	Mode            *string `json:"mode,omitempty"`
	LastResumeToken *string `json:"last_resume_token,omitempty"`
	HostRuntime     *string `json:"host_runtime,omitempty"`
	AppDataDir      *string `json:"app_data_dir,omitempty"`
	LastPromptHash  *string `json:"last_prompt_hash,omitempty"`
	LastPromptAtMs  *int64  `json:"last_prompt_at_ms,omitempty"`
	UpdatedAtMs     int64   `json:"updated_at_ms"`
}

// ConversationStateUpdate holds partial updates merged into AntigravityConversationState.
type ConversationStateUpdate struct {
	Title         string
	SessionID     string
	SessionSecret string
	Mode          string
	HostRuntime   string
	AppDataDir    string
}

func isValidConversationID(raw string) (string, bool) {
	trimmed, ok := client.NonEmptyTrimmed(raw)
	if !ok {
		return "", false
	}
	for _, r := range trimmed {
		if unicode.IsControl(r) {
			return "", false
		}
	}
	return trimmed, true
}

// MergeConversationState purely merges update into an optional existing AntigravityConversationState.
func MergeConversationState(
	existing *AntigravityConversationState,
	conversationID string,
	update ConversationStateUpdate,
	nowMs int64,
) *AntigravityConversationState {
	convID, ok := isValidConversationID(conversationID)
	if !ok {
		return nil
	}
	pickStr := func(incoming string, prev *string) *string {
		if clean, ok := client.NonEmptyTrimmed(incoming); ok {
			return &clean
		}
		if prev != nil {
			cp := *prev
			return &cp
		}
		return nil
	}

	var prevTitle, prevSID, prevSec, prevMode, prevResume, prevHost, prevAppData, prevHash *string
	var prevPromptAt *int64
	if existing != nil {
		prevTitle = existing.Title
		prevSID = existing.SessionID
		prevSec = existing.SessionSecret
		prevMode = existing.Mode
		prevResume = existing.LastResumeToken
		prevHost = existing.HostRuntime
		prevAppData = existing.AppDataDir
		prevHash = existing.LastPromptHash
		prevPromptAt = existing.LastPromptAtMs
	}

	var sid *string
	if clean, ok := client.NonEmptyTrimmed(update.SessionID); ok {
		if parsed, err := core.ParseSessionId(clean); err == nil {
			s := parsed.String()
			sid = &s
		}
	}
	if sid == nil && prevSID != nil {
		cp := *prevSID
		sid = &cp
	}

	var sec *string
	if clean, ok := client.NonEmptyTrimmed(update.SessionSecret); ok {
		if parsed, err := core.ParseSessionSecret(clean); err == nil {
			s := parsed.Expose()
			sec = &s
		}
	}
	if sec == nil && prevSec != nil {
		cp := *prevSec
		sec = &cp
	}

	var mode *string
	if clean, ok := client.NonEmptyTrimmed(update.Mode); ok {
		if parsed, err := core.ParseRegisterMode(clean); err == nil {
			s := string(parsed)
			mode = &s
		}
	}
	if mode == nil && prevMode != nil {
		cp := *prevMode
		mode = &cp
	}

	return &AntigravityConversationState{
		ConversationID:  convID,
		Title:           pickStr(update.Title, prevTitle),
		SessionID:       sid,
		SessionSecret:   sec,
		Mode:            mode,
		LastResumeToken: pickStr("", prevResume),
		HostRuntime:     pickStr(update.HostRuntime, prevHost),
		AppDataDir:      pickStr(update.AppDataDir, prevAppData),
		LastPromptHash:  pickStr("", prevHash),
		LastPromptAtMs:  prevPromptAt,
		UpdatedAtMs:     nowMs,
	}
}

// LoadConversationState loads the cached AntigravityConversationState for conversationID.
func LoadConversationState(stateDir, conversationID string) (*AntigravityConversationState, bool) {
	if stateDir == "" || strings.TrimSpace(conversationID) == "" {
		return nil, false
	}
	state, ok := client.ReadLockedJSON[AntigravityConversationState](stateDir, conversationID)
	if !ok {
		return nil, false
	}
	return &state, true
}

// UpdateConversationState atomically merges update into <stateDir>/<conversationID>.json (0o600).
func UpdateConversationState(
	stateDir string,
	conversationID string,
	update ConversationStateUpdate,
	nowMs int64,
) (*AntigravityConversationState, error) {
	if stateDir == "" {
		return nil, nil
	}
	return client.UpdateLockedJSON(stateDir, conversationID, func(existing *AntigravityConversationState) *AntigravityConversationState {
		return MergeConversationState(existing, conversationID, update, nowMs)
	})
}

// RecordConversationTitle persists a resolved conversation title while preserving cached credentials.
func RecordConversationTitle(stateDir, conversationID, title string, nowMs int64) (*AntigravityConversationState, error) {
	clean, ok := client.NonEmptyTrimmed(title)
	if !ok {
		return nil, nil
	}
	return UpdateConversationState(stateDir, conversationID, ConversationStateUpdate{Title: clean}, nowMs)
}

// RecordRegistrationCredentials persists session_id and session_secret while preserving title.
func RecordRegistrationCredentials(stateDir, conversationID, sessionID, sessionSecret string, nowMs int64) (*AntigravityConversationState, error) {
	sid, ok1 := client.NonEmptyTrimmed(sessionID)
	sec, ok2 := client.NonEmptyTrimmed(sessionSecret)
	if !ok1 || !ok2 {
		return nil, nil
	}
	return UpdateConversationState(stateDir, conversationID, ConversationStateUpdate{
		SessionID:     sid,
		SessionSecret: sec,
	}, nowMs)
}

// RecordRegistrationCredentialsClearingStaleTitle persists credentials and clears any cached title differing from sessionID.
func RecordRegistrationCredentialsClearingStaleTitle(
	stateDir, conversationID, sessionID, sessionSecret, mode string,
	nowMs int64,
) (*AntigravityConversationState, error) {
	sid, ok1 := client.NonEmptyTrimmed(sessionID)
	sec, ok2 := client.NonEmptyTrimmed(sessionSecret)
	if !ok1 || !ok2 || stateDir == "" {
		return nil, nil
	}
	return client.UpdateLockedJSON(stateDir, conversationID, func(existing *AntigravityConversationState) *AntigravityConversationState {
		if existing != nil {
			if prevTitle, ok := client.NonEmptyTrimmedPtr(existing.Title); ok && prevTitle != sid {
				existing.Title = nil
			}
		}
		return MergeConversationState(existing, conversationID, ConversationStateUpdate{
			SessionID:     sid,
			SessionSecret: sec,
			Mode:          mode,
		}, nowMs)
	})
}

// RecordResumeTokenHandled records resumeToken on the conversation state.
func RecordResumeTokenHandled(stateDir, conversationID, resumeToken string, nowMs int64) (*AntigravityConversationState, error) {
	cid, ok1 := client.NonEmptyTrimmed(conversationID)
	tok, ok2 := client.NonEmptyTrimmed(resumeToken)
	if !ok1 || !ok2 || stateDir == "" {
		return nil, nil
	}
	return client.UpdateLockedJSON(stateDir, cid, func(existing *AntigravityConversationState) *AntigravityConversationState {
		merged := MergeConversationState(existing, cid, ConversationStateUpdate{}, nowMs)
		if merged == nil {
			return nil
		}
		merged.LastResumeToken = &tok
		return merged
	})
}

// IsDuplicatePreInvocationAndRecord checks whether prompt was already handled within
// PreInvocationDedupeWindowMs and atomically records it if not.
func IsDuplicatePreInvocationAndRecord(stateDir, conversationID, prompt string, nowMs int64) bool {
	if stateDir == "" || strings.TrimSpace(conversationID) == "" {
		return false
	}
	hash := fmt.Sprintf("%016x", client.FNV1a64([]byte(strings.TrimSpace(prompt))))
	duplicate := false
	_, _ = client.UpdateLockedJSON(stateDir, conversationID, func(existing *AntigravityConversationState) *AntigravityConversationState {
		if existing != nil && existing.LastPromptHash != nil && *existing.LastPromptHash == hash && existing.LastPromptAtMs != nil {
			age := nowMs - *existing.LastPromptAtMs
			if age >= 0 && age <= PreInvocationDedupeWindowMs {
				duplicate = true
				return nil
			}
		}
		merged := MergeConversationState(existing, conversationID, ConversationStateUpdate{}, nowMs)
		if merged == nil {
			return nil
		}
		merged.LastPromptHash = &hash
		ts := nowMs
		merged.LastPromptAtMs = &ts
		return merged
	})
	return duplicate
}

// AntigravitySurfaceState maps a (surface_key, cwd) pair to its latest conversation ID.
type AntigravitySurfaceState struct {
	ConversationID string  `json:"conversation_id"`
	SessionID      *string `json:"session_id,omitempty"`
	Cwd            string  `json:"cwd"`
	SurfaceKey     string  `json:"surface_key"`
	UpdatedAtMs    int64   `json:"updated_at_ms"`
}

// CanonicalizeWorkspacePath normalizes cwd via EvalSymlinks when possible.
func CanonicalizeWorkspacePath(cwd string) (string, bool) {
	trimmed, ok := client.NonEmptyTrimmed(cwd)
	if !ok {
		return "", false
	}
	if resolved, err := filepath.EvalSymlinks(trimmed); err == nil && resolved != "" {
		return resolved, true
	}
	return trimmed, true
}

// SurfaceStatePath resolves <stateDir>/surfaces/<sanitized-surface>-<fnv1a128>.json.
func SurfaceStatePath(stateDir string, surfaceKey SurfaceKey, cwd string) (string, bool) {
	wire := surfaceKey.WireString()
	canonicalCwd, ok := CanonicalizeWorkspacePath(cwd)
	if !ok {
		return "", false
	}
	prefixFull, ok := client.SanitizeFilenameComponent(wire)
	if !ok {
		return "", false
	}
	prefix := prefixFull
	if len(prefix) > maxSurfacePrefixLen {
		prefix = prefix[:maxSurfacePrefixLen]
	}
	digest := client.FNV1a128Hex([]byte(wire), []byte(canonicalCwd))
	return filepath.Join(stateDir, surfaceStateSubdir, prefix+"-"+digest+".json"), true
}

// LoadSurfaceConversationState loads the persisted AntigravitySurfaceState for (surfaceKey, cwd).
func LoadSurfaceConversationState(stateDir string, surfaceKey SurfaceKey, cwd string) (*AntigravitySurfaceState, bool) {
	canonicalCwd, ok := CanonicalizeWorkspacePath(cwd)
	if !ok {
		return nil, false
	}
	path, ok := SurfaceStatePath(stateDir, surfaceKey, cwd)
	if !ok {
		return nil, false
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		return nil, false
	}
	var state AntigravitySurfaceState
	if json.Unmarshal(raw, &state) != nil {
		return nil, false
	}
	if state.SurfaceKey != surfaceKey.WireString() || state.Cwd != canonicalCwd {
		return nil, false
	}
	return &state, true
}

// RecordSurfaceConversationState atomically persists the surface-to-conversation mapping with 0o600 permissions.
func RecordSurfaceConversationState(
	stateDir string,
	surfaceKey SurfaceKey,
	cwd string,
	conversationID string,
	sessionID string,
	nowMs int64,
) (*AntigravitySurfaceState, error) {
	canonicalCwd, ok1 := CanonicalizeWorkspacePath(cwd)
	cleanConvID, ok2 := isValidConversationID(conversationID)
	if !ok1 || !ok2 || stateDir == "" {
		return nil, nil
	}
	path, ok := SurfaceStatePath(stateDir, surfaceKey, cwd)
	if !ok {
		return nil, nil
	}
	existing, _ := LoadSurfaceConversationState(stateDir, surfaceKey, cwd)
	var mergedSID *string
	if cleanSID, ok := client.NonEmptyTrimmed(sessionID); ok {
		if parsed, err := core.ParseSessionId(cleanSID); err == nil {
			s := parsed.String()
			mergedSID = &s
		}
	}
	if mergedSID == nil && existing != nil && existing.ConversationID == cleanConvID && existing.SessionID != nil {
		cp := *existing.SessionID
		mergedSID = &cp
	}
	rec := AntigravitySurfaceState{
		ConversationID: cleanConvID,
		SessionID:      mergedSID,
		Cwd:            canonicalCwd,
		SurfaceKey:     surfaceKey.WireString(),
		UpdatedAtMs:    nowMs,
	}
	payload, err := json.MarshalIndent(rec, "", "  ")
	if err != nil {
		return nil, err
	}
	if err := client.EnsureOwnerOnlyDir(stateDir); err != nil {
		return nil, err
	}
	if err := client.WriteOwnerOnlyAtomic(path, payload); err != nil {
		return nil, err
	}
	return &rec, nil
}

// DisplayQueueDir resolves <stateDir>/display/<sanitized_conversation_id>.
func DisplayQueueDir(stateDir, conversationID string) (string, bool) {
	cleanConv, ok := client.NonEmptyTrimmed(conversationID)
	if !ok || stateDir == "" {
		return "", false
	}
	stem, ok := client.SanitizeFilenameComponent(cleanConv)
	if !ok {
		return "", false
	}
	return filepath.Join(stateDir, displayQueueSubdir, stem), true
}

// EnqueueDisplayCard atomically appends a formatted Markdown card into the 0o600 per-conversation queue.
func EnqueueDisplayCard(stateDir, conversationID, markdown string, nowMs int64) (bool, error) {
	trimmed := strings.TrimSpace(markdown)
	if trimmed == "" {
		return false, nil
	}
	queueDir, ok := DisplayQueueDir(stateDir, conversationID)
	if !ok {
		return false, nil
	}
	for _, d := range []string{stateDir, filepath.Join(stateDir, displayQueueSubdir), queueDir} {
		if err := client.EnsureOwnerOnlyDir(d); err != nil {
			return false, err
		}
	}
	ts := max(nowMs, 0)
	filename := fmt.Sprintf("%016d-%s.md", ts, strings.ReplaceAll(uuid.NewString(), "-", ""))
	if err := client.WriteOwnerOnlyAtomic(filepath.Join(queueDir, filename), []byte(trimmed)); err != nil {
		return false, err
	}
	return true, nil
}

// DrainDisplayCards atomically claims, reads, and deletes all pending Markdown cards in chronological order.
func DrainDisplayCards(stateDir, conversationID string) (string, bool) {
	queueDir, ok := DisplayQueueDir(stateDir, conversationID)
	if !ok {
		return "", false
	}
	entries, err := os.ReadDir(queueDir)
	if err != nil {
		return "", false
	}
	var cardPaths []string
	for _, entry := range entries {
		name := entry.Name()
		if entry.IsDir() || strings.HasPrefix(name, ".") || !strings.HasSuffix(name, ".md") {
			continue
		}
		cardPaths = append(cardPaths, filepath.Join(queueDir, name))
	}
	sort.Strings(cardPaths)

	var cards []string
	for _, path := range cardPaths {
		stem := strings.TrimSuffix(filepath.Base(path), ".md")
		claimPath := filepath.Join(queueDir, fmt.Sprintf(".%s.%s.claiming", stem, strings.ReplaceAll(uuid.NewString(), "-", "")))
		if os.Rename(path, claimPath) != nil {
			continue
		}
		raw, readErr := os.ReadFile(claimPath)
		_ = os.Remove(claimPath)
		if readErr == nil {
			if trimmed := strings.TrimSpace(string(raw)); trimmed != "" {
				cards = append(cards, trimmed)
			}
		}
	}
	if len(cards) == 0 {
		return "", false
	}
	return strings.Join(cards, "\n\n"), true
}

// ParseSemverTriple extracts the first M.m.p triple from a version string (e.g. "cli-1.5.29").
func ParseSemverTriple(raw string) (int, int, int, bool) {
	for i := 0; i < len(raw); i++ {
		if raw[i] < '0' || raw[i] > '9' {
			continue
		}
		rest := raw[i:]
		// Read three dot-separated numbers.
		readNum := func(s string) (int, string, bool) {
			j := 0
			for j < len(s) && s[j] >= '0' && s[j] <= '9' {
				j++
			}
			if j == 0 {
				return 0, "", false
			}
			v, err := strconv.Atoi(s[:j])
			if err != nil {
				return 0, "", false
			}
			return v, s[j:], true
		}
		maj, r1, ok := readNum(rest)
		if !ok || !strings.HasPrefix(r1, ".") {
			continue
		}
		minV, r2, ok := readNum(r1[1:])
		if !ok || !strings.HasPrefix(r2, ".") {
			continue
		}
		pat, _, ok := readNum(r2[1:])
		if !ok {
			continue
		}
		return maj, minV, pat, true
	}
	return 0, 0, 0, false
}

// IsUserMarkdownSafe reports whether agyVersion is >= 1.5.29 (safe to emit metadata.user_markdown).
func IsUserMarkdownSafe(agyVersion string) bool {
	maj, minV, pat, ok := ParseSemverTriple(agyVersion)
	if !ok {
		return false
	}
	if maj != 1 {
		return maj > 1
	}
	if minV != 5 {
		return minV > 5
	}
	return pat >= 29
}

// DetectAgyVersionFromEnv reads ANTIGRAVITY_LS_VERSION from the process environment (zero-cost).
func DetectAgyVersionFromEnv() string {
	return client.ReadNonEmptyEnv(EnvAntigravityLSVersion)
}
