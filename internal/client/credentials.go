package client

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"

	"github.com/nhooey/agentelegraph/internal/core/harness"
)

const (
	// EnvSessionID overrides the caller's session_id for CLI fast-paths.
	EnvSessionID = "AGENTELEGRAPH_SESSION_ID"

	// EnvSessionSecret overrides the caller's session_secret for CLI fast-paths.
	EnvSessionSecret = "AGENTELEGRAPH_SESSION_SECRET"

	// EnvLaunchName carries the pre-named session title from `agentelegraph launch`.
	EnvLaunchName = "AGENTELEGRAPH_LAUNCH_NAME"

	// EnvLaunchMode carries the registration mode from `agentelegraph launch`.
	EnvLaunchMode = "AGENTELEGRAPH_LAUNCH_MODE"

	// EnvTmuxPane is the active tmux pane identifier used for surface mapping.
	EnvTmuxPane = "TMUX_PANE"
)

// ResolvedCredentials holds resolved caller session_id and session_secret for authenticated HTTP requests.
type ResolvedCredentials struct {
	SessionID     string
	SessionSecret string
}

// CredentialResolutionContext provides injectable directories and cwd for hermetic credential resolution.
type CredentialResolutionContext struct {
	HarnessStateDirs map[harness.Harness]string
	Cwd              string
}

// ResolveCredentialsFromEnv resolves caller credentials from explicit CLI flags, environment
// variables, and unified local credential caches across all supported harnesses.
func ResolveCredentialsFromEnv(explicitSessionID, explicitSecret string) ResolvedCredentials {
	dirs := make(map[harness.Harness]string)
	for _, a := range harness.All() {
		if dir := DefaultHarnessStateDir(a.Harness); dir != "" {
			dirs[a.Harness] = dir
		}
	}
	cwd, _ := os.Getwd()
	ctx := CredentialResolutionContext{
		HarnessStateDirs: dirs,
		Cwd:              cwd,
	}
	return ResolveCredentialsWith(explicitSessionID, explicitSecret, ctx, os.LookupEnv)
}

func applyAmbientCredential(sessionID, sessionSecret *string, cachedID, cachedSecret string) {
	cleanID, hasID := NonEmptyTrimmed(cachedID)
	cleanSecret, hasSecret := NonEmptyTrimmed(cachedSecret)
	if *sessionID == "" && hasID {
		*sessionID = cleanID
	}
	if *sessionSecret == "" && *sessionID != "" && hasID && *sessionID == cleanID && hasSecret {
		*sessionSecret = cleanSecret
	}
}

type agyConvStateView struct {
	ConversationID string  `json:"conversation_id"`
	Title          *string `json:"title,omitempty"`
	SessionID      *string `json:"session_id,omitempty"`
	SessionSecret  *string `json:"session_secret,omitempty"`
}

type agySurfaceStateView struct {
	ConversationID string  `json:"conversation_id"`
	SessionID      *string `json:"session_id,omitempty"`
	Cwd            string  `json:"cwd"`
	SurfaceKey     string  `json:"surface_key"`
}

func loadAgySurfaceView(agyDir, surfaceWire, cwd string) *agySurfaceStateView {
	if agyDir == "" || surfaceWire == "" || strings.TrimSpace(cwd) == "" {
		return nil
	}
	canonicalCwd := cwd
	if resolved, err := filepath.EvalSymlinks(cwd); err == nil && resolved != "" {
		canonicalCwd = resolved
	} else if abs, err := filepath.Abs(cwd); err == nil {
		canonicalCwd = abs
	}
	prefixFull, ok := SanitizeFilenameComponent(surfaceWire)
	if !ok {
		return nil
	}
	prefix := prefixFull
	if len(prefix) > 64 {
		prefix = prefix[:64]
	}
	digest := FNV1a128Hex([]byte(surfaceWire), []byte(canonicalCwd))
	path := filepath.Join(agyDir, "surfaces", prefix+"-"+digest+".json")
	raw, err := os.ReadFile(path)
	if err != nil {
		return nil
	}
	var state agySurfaceStateView
	if json.Unmarshal(raw, &state) != nil {
		return nil
	}
	if state.SurfaceKey != surfaceWire || state.Cwd != canonicalCwd {
		return nil
	}
	return &state
}

// ResolveCredentialsWith resolves caller credentials using injectable directories and env lookup.
func ResolveCredentialsWith(
	explicitSessionID string,
	explicitSecret string,
	ctx CredentialResolutionContext,
	lookup func(string) (string, bool),
) ResolvedCredentials {
	lookupTrimmed := func(key string) string {
		v, ok := lookup(key)
		if !ok {
			return ""
		}
		return strings.TrimSpace(v)
	}

	sessionID := strings.TrimSpace(explicitSessionID)
	if sessionID == "" {
		sessionID = lookupTrimmed(EnvSessionID)
	}
	sessionSecret := strings.TrimSpace(explicitSecret)
	if sessionSecret == "" {
		sessionSecret = lookupTrimmed(EnvSessionSecret)
	}

	// 1. Antigravity conversation state via ANTIGRAVITY_CONVERSATION_ID.
	if (sessionID == "" || sessionSecret == "") && ctx.HarnessStateDirs != nil {
		if agyDir := ctx.HarnessStateDirs[harness.HarnessAntigravity]; agyDir != "" {
			if convID := lookupTrimmed(harness.EnvAntigravityConversationID); convID != "" {
				if state, ok := ReadLockedJSON[agyConvStateView](agyDir, convID); ok {
					cachedID, _ := NonEmptyTrimmedPtr(state.SessionID)
					if cachedID == "" {
						cachedID, _ = NonEmptyTrimmedPtr(state.Title)
					}
					cachedSec, _ := NonEmptyTrimmedPtr(state.SessionSecret)
					applyAmbientCredential(&sessionID, &sessionSecret, cachedID, cachedSec)
				}
			}
		}
	}

	// 2. Antigravity surface state via TMUX_PANE + cwd.
	if (sessionID == "" || sessionSecret == "") && ctx.HarnessStateDirs != nil && ctx.Cwd != "" {
		if agyDir := ctx.HarnessStateDirs[harness.HarnessAntigravity]; agyDir != "" {
			if pane := lookupTrimmed(EnvTmuxPane); pane != "" {
				surfaceWire := "tmux:" + pane
				if surf := loadAgySurfaceView(agyDir, surfaceWire, ctx.Cwd); surf != nil {
					var convState *agyConvStateView
					if st, ok := ReadLockedJSON[agyConvStateView](agyDir, surf.ConversationID); ok {
						convState = &st
					}
					var cachedID, cachedSec string
					if convState != nil {
						cachedID, _ = NonEmptyTrimmedPtr(convState.SessionID)
						cachedSec, _ = NonEmptyTrimmedPtr(convState.SessionSecret)
					}
					if cachedID == "" {
						cachedID, _ = NonEmptyTrimmedPtr(surf.SessionID)
					}
					if cachedID == "" && convState != nil {
						cachedID, _ = NonEmptyTrimmedPtr(convState.Title)
					}
					applyAmbientCredential(&sessionID, &sessionSecret, cachedID, cachedSec)
				}
			}
		}
	}

	// 3. Harness ambient session-ID credential caches (e.g. CLAUDE_SESSION_ID -> secrets/, GROK_SESSION_ID -> grok/).
	for _, a := range harness.All() {
		if sessionID != "" && sessionSecret != "" {
			break
		}
		if a.AmbientSessionIDEnvVar == "" || ctx.HarnessStateDirs == nil {
			continue
		}
		stateDir := ctx.HarnessStateDirs[a.Harness]
		if stateDir == "" {
			continue
		}
		ambientSID := lookupTrimmed(a.AmbientSessionIDEnvVar)
		if ambientSID == "" {
			continue
		}
		if cached, ok := LoadCredentialInDir(stateDir, ambientSID); ok {
			cid, _ := NonEmptyTrimmedPtr(cached.SessionID)
			csec, _ := NonEmptyTrimmedPtr(cached.SessionSecret)
			applyAmbientCredential(&sessionID, &sessionSecret, cid, csec)
		}
	}

	// 4. Fallback session_id from AGENTELEGRAPH_LAUNCH_NAME.
	if sessionID == "" {
		sessionID = lookupTrimmed(EnvLaunchName)
	}

	// 5. If session_id is known but session_secret is still missing, scan configured harness stores by exact session_id.
	if sessionID != "" && sessionSecret == "" && ctx.HarnessStateDirs != nil {
		dirs := make([]HarnessDir, 0, len(ctx.HarnessStateDirs))
		for _, a := range harness.All() {
			if dir := ctx.HarnessStateDirs[a.Harness]; dir != "" {
				dirs = append(dirs, HarnessDir{Harness: a.Harness, Dir: dir})
			}
		}
		if rec, ok := FindCredentialAcrossDirsBySessionID(dirs, sessionID); ok {
			if sec, ok := NonEmptyTrimmedPtr(rec.SessionSecret); ok {
				sessionSecret = sec
			}
		}
	}

	return ResolvedCredentials{
		SessionID:     sessionID,
		SessionSecret: sessionSecret,
	}
}
