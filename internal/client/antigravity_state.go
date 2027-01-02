package client

import (
	"os"
	"path/filepath"
	"strings"
	"unicode"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	// EnvAntigravityAppDataDir carries Antigravity's app data directory when set.
	EnvAntigravityAppDataDir = "ANTIGRAVITY_APP_DATA_DIR"

	surfaceStateSubdir  = "surfaces"
	maxSurfacePrefixLen = 64
)

// DefaultAntigravityStateDir returns $XDG_STATE_HOME/agentelegraph/antigravity.
func DefaultAntigravityStateDir() string {
	return DefaultHarnessStateDir(harness.HarnessAntigravity)
}

// SurfaceKey identifies a multiplexer surface persisted as "tmux:<pane>".
type SurfaceKey struct {
	TmuxPane string
}

// ParseSurfaceKey parses a canonical "tmux:<pane>" string.
func ParseSurfaceKey(raw string) (*SurfaceKey, bool) {
	trimmed, ok := NonEmptyTrimmed(raw)
	if !ok {
		return nil, false
	}
	if pane, hasPrefix := strings.CutPrefix(trimmed, "tmux:"); hasPrefix {
		if clean, ok := NonEmptyTrimmed(pane); ok {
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
	if pane, ok := lookup(EnvTmuxPane); ok {
		if clean, ok := NonEmptyTrimmed(pane); ok {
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
	ConversationID           string  `json:"conversation_id"`
	Title                    *string `json:"title,omitempty"`
	SessionID                *string `json:"session_id,omitempty"`
	SessionSecret            *string `json:"session_secret,omitempty"`
	Mode                     *string `json:"mode,omitempty"`
	LastResumeToken          *string `json:"last_resume_token,omitempty"`
	HostRuntime              *string `json:"host_runtime,omitempty"`
	AppDataDir               *string `json:"app_data_dir,omitempty"`
	LastPromptHash           *string `json:"last_prompt_hash,omitempty"`
	LastPromptAtMs           *int64  `json:"last_prompt_at_ms,omitempty"`
	LastHandledUserStepIndex *int64  `json:"last_handled_user_step_index,omitempty"`
	UpdatedAtMs              int64   `json:"updated_at_ms"`
}

// ConversationStateUpdate holds partial updates merged into AntigravityConversationState.
type ConversationStateUpdate struct {
	Title           string
	SessionID       string
	SessionSecret   string
	Mode            string
	HostRuntime     string
	AppDataDir      string
	ClearStaleTitle bool
}

func isValidConversationID(raw string) (string, bool) {
	trimmed, ok := NonEmptyTrimmed(raw)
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

func cloneInt64Ptr(v *int64) *int64 {
	if v == nil {
		return nil
	}
	cp := *v
	return &cp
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
		if clean, ok := NonEmptyTrimmed(incoming); ok {
			return &clean
		}
		if prev != nil {
			cp := *prev
			return &cp
		}
		return nil
	}

	var prevTitle, prevSID, prevSec, prevMode, prevResume, prevHost, prevAppData, prevHash *string
	var prevPromptAt, prevUserStep *int64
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
		prevUserStep = existing.LastHandledUserStepIndex
	}

	var sid *string
	if clean, ok := NonEmptyTrimmed(update.SessionID); ok {
		if parsed, err := core.ParseSessionId(clean); err == nil {
			s := parsed.String()
			sid = &s
		}
	}
	if sid == nil && prevSID != nil {
		cp := *prevSID
		sid = &cp
	}

	if update.ClearStaleTitle && sid != nil && prevTitle != nil {
		if cleanPrevTitle, ok := NonEmptyTrimmed(*prevTitle); ok && cleanPrevTitle != *sid {
			prevTitle = nil
		}
	}

	var sec *string
	if clean, ok := NonEmptyTrimmed(update.SessionSecret); ok {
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
	if clean, ok := NonEmptyTrimmed(update.Mode); ok {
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
		ConversationID:           convID,
		Title:                    pickStr(update.Title, prevTitle),
		SessionID:                sid,
		SessionSecret:            sec,
		Mode:                     mode,
		LastResumeToken:          pickStr("", prevResume),
		HostRuntime:              pickStr(update.HostRuntime, prevHost),
		AppDataDir:               pickStr(update.AppDataDir, prevAppData),
		LastPromptHash:           pickStr("", prevHash),
		LastPromptAtMs:           cloneInt64Ptr(prevPromptAt),
		LastHandledUserStepIndex: cloneInt64Ptr(prevUserStep),
		UpdatedAtMs:              nowMs,
	}
}

// LoadConversationState loads the cached AntigravityConversationState for conversationID.
func LoadConversationState(stateDir, conversationID string) (*AntigravityConversationState, bool) {
	if stateDir == "" || strings.TrimSpace(conversationID) == "" {
		return nil, false
	}
	state, ok := ReadLockedJSON[AntigravityConversationState](stateDir, conversationID)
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
	return UpdateLockedJSON(stateDir, conversationID, func(existing *AntigravityConversationState) *AntigravityConversationState {
		return MergeConversationState(existing, conversationID, update, nowMs)
	})
}

// RecordConversationTitle persists a resolved conversation title while preserving cached credentials.
func RecordConversationTitle(stateDir, conversationID, title string, nowMs int64) (*AntigravityConversationState, error) {
	clean, ok := NonEmptyTrimmed(title)
	if !ok {
		return nil, nil
	}
	return UpdateConversationState(stateDir, conversationID, ConversationStateUpdate{Title: clean}, nowMs)
}

// RecordRegistrationCredentials persists session_id and session_secret while preserving title.
func RecordRegistrationCredentials(stateDir, conversationID, sessionID, sessionSecret string, nowMs int64) (*AntigravityConversationState, error) {
	sid, ok1 := NonEmptyTrimmed(sessionID)
	sec, ok2 := NonEmptyTrimmed(sessionSecret)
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
	stateDir, conversationID, sessionID, sessionSecret, mode, appDataDir string,
	nowMs int64,
) (*AntigravityConversationState, error) {
	sid, ok1 := NonEmptyTrimmed(sessionID)
	sec, ok2 := NonEmptyTrimmed(sessionSecret)
	if !ok1 || !ok2 || stateDir == "" {
		return nil, nil
	}
	return UpdateConversationState(stateDir, conversationID, ConversationStateUpdate{
		SessionID:       sid,
		SessionSecret:   sec,
		Mode:            mode,
		AppDataDir:      appDataDir,
		ClearStaleTitle: true,
	}, nowMs)
}

// RecordResumeTokenHandled records resumeToken on the conversation state.
func RecordResumeTokenHandled(stateDir, conversationID, resumeToken string, nowMs int64) (*AntigravityConversationState, error) {
	cid, ok1 := NonEmptyTrimmed(conversationID)
	tok, ok2 := NonEmptyTrimmed(resumeToken)
	if !ok1 || !ok2 || stateDir == "" {
		return nil, nil
	}
	return UpdateLockedJSON(stateDir, cid, func(existing *AntigravityConversationState) *AntigravityConversationState {
		merged := MergeConversationState(existing, cid, ConversationStateUpdate{}, nowMs)
		if merged == nil {
			return nil
		}
		merged.LastResumeToken = &tok
		return merged
	})
}

// AntigravitySurfaceState maps a (surface_key, cwd) pair to its latest conversation ID.
type AntigravitySurfaceState struct {
	ConversationID string  `json:"conversation_id"`
	SessionID      *string `json:"session_id,omitempty"`
	Cwd            string  `json:"cwd"`
	SurfaceKey     string  `json:"surface_key"`
	UpdatedAtMs    int64   `json:"updated_at_ms"`
}

// CanonicalizeWorkspacePath resolves cwd to an absolute path and normalizes symlinks when
// possible, falling back to a cleaned absolute path when the target does not yet exist.
func CanonicalizeWorkspacePath(cwd string) (string, bool) {
	trimmed, ok := NonEmptyTrimmed(cwd)
	if !ok {
		return "", false
	}
	candidate := trimmed
	if !filepath.IsAbs(candidate) {
		if abs, err := filepath.Abs(candidate); err == nil && abs != "" {
			candidate = abs
		}
	}
	if resolved, err := filepath.EvalSymlinks(candidate); err == nil && resolved != "" {
		return filepath.Clean(resolved), true
	}
	return filepath.Clean(candidate), true
}

func surfaceStateDir(stateDir string) string {
	return filepath.Join(stateDir, surfaceStateSubdir)
}

func surfaceStateKey(surfaceKey SurfaceKey, canonicalCwd string) (string, bool) {
	wire := surfaceKey.WireString()
	prefixFull, ok := SanitizeFilenameComponent(wire)
	if !ok {
		return "", false
	}
	prefix := prefixFull
	if len(prefix) > maxSurfacePrefixLen {
		prefix = prefix[:maxSurfacePrefixLen]
	}
	digest := FNV1a128Hex([]byte(wire), []byte(canonicalCwd))
	return prefix + "-" + digest, true
}

// SurfaceStatePath resolves <stateDir>/surfaces/<sanitized-surface>-<fnv1a128>.json.
func SurfaceStatePath(stateDir string, surfaceKey SurfaceKey, cwd string) (string, bool) {
	if stateDir == "" {
		return "", false
	}
	canonicalCwd, ok := CanonicalizeWorkspacePath(cwd)
	if !ok {
		return "", false
	}
	key, ok := surfaceStateKey(surfaceKey, canonicalCwd)
	if !ok {
		return "", false
	}
	return EntryPath(surfaceStateDir(stateDir), key)
}

// LoadSurfaceConversationState loads the persisted AntigravitySurfaceState for (surfaceKey, cwd) under a shared lock.
func LoadSurfaceConversationState(stateDir string, surfaceKey SurfaceKey, cwd string) (*AntigravitySurfaceState, bool) {
	if stateDir == "" {
		return nil, false
	}
	canonicalCwd, ok := CanonicalizeWorkspacePath(cwd)
	if !ok {
		return nil, false
	}
	key, ok := surfaceStateKey(surfaceKey, canonicalCwd)
	if !ok {
		return nil, false
	}
	state, ok := ReadLockedJSON[AntigravitySurfaceState](surfaceStateDir(stateDir), key)
	if !ok {
		return nil, false
	}
	if state.SurfaceKey != surfaceKey.WireString() || state.Cwd != canonicalCwd {
		return nil, false
	}
	return &state, true
}

// RecordSurfaceConversationState atomically persists the surface-to-conversation mapping under an exclusive file lock.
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
	key, ok := surfaceStateKey(surfaceKey, canonicalCwd)
	if !ok {
		return nil, nil
	}
	if err := EnsureOwnerOnlyDir(stateDir); err != nil {
		return nil, err
	}
	wire := surfaceKey.WireString()
	return UpdateLockedJSON(surfaceStateDir(stateDir), key, func(existing *AntigravitySurfaceState) *AntigravitySurfaceState {
		if existing != nil && (existing.SurfaceKey != wire || existing.Cwd != canonicalCwd) {
			existing = nil
		}
		var mergedSID *string
		if cleanSID, ok := NonEmptyTrimmed(sessionID); ok {
			if parsed, err := core.ParseSessionId(cleanSID); err == nil {
				s := parsed.String()
				mergedSID = &s
			}
		}
		if mergedSID == nil && existing != nil && existing.ConversationID == cleanConvID && existing.SessionID != nil {
			cp := *existing.SessionID
			mergedSID = &cp
		}
		return &AntigravitySurfaceState{
			ConversationID: cleanConvID,
			SessionID:      mergedSID,
			Cwd:            canonicalCwd,
			SurfaceKey:     wire,
			UpdatedAtMs:    nowMs,
		}
	})
}
