package launch

import (
	"context"
	"time"

	"github.com/nhooey/agentelegraph/internal/client"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/harness"
	"github.com/nhooey/agentelegraph/internal/hooks"
)

const (
	cancelHTTPTimeout  = 750 * time.Millisecond
	readerDrainTimeout = 250 * time.Millisecond
)

func lookupCachedSecretInStateDir(dir, conversationID string, sessionID core.SessionId) string {
	if dir == "" {
		return ""
	}
	if conversationID != "" {
		if rec, ok := client.LoadCredentialInDir(dir, conversationID); ok {
			if sec, ok := client.NonEmptyTrimmedPtr(rec.SessionSecret); ok {
				return sec
			}
		}
	}
	if rec, ok := client.FindCredentialInDirBySessionID(dir, harness.HarnessAntigravity, sessionID.String()); ok {
		if sec, ok := client.NonEmptyTrimmedPtr(rec.SessionSecret); ok {
			return sec
		}
	}
	if rec, ok := client.LoadCredentialInDir(dir, sessionID.String()); ok {
		if sec, ok := client.NonEmptyTrimmedPtr(rec.SessionSecret); ok {
			return sec
		}
	}
	return ""
}

// ResolveCancelCredentials resolves the exact session_id and optional session_secret to cancel
// for an exiting agy PTY session without ever performing a workspace-wide sweep.
func ResolveCancelCredentials(ctx PtyCancelContext, conversationID, stateDir string) (core.SessionId, string, bool) {
	if conversationID != "" && stateDir != "" {
		var resolvedID core.SessionId
		var hasID bool
		if st, ok := hooks.LoadConversationState(stateDir, conversationID); ok && st != nil {
			if sidStr, ok := client.NonEmptyTrimmedPtr(st.SessionID); ok {
				if parsed, err := core.ParseSessionId(sidStr); err == nil {
					resolvedID = parsed
					hasID = true
				}
			}
			if !hasID {
				if titleStr, ok := client.NonEmptyTrimmedPtr(st.Title); ok {
					if parsed, err := core.ParseSessionId(titleStr); err == nil {
						resolvedID = parsed
						hasID = true
					}
				}
			}
		}
		if !hasID {
			if rec, ok := client.LoadCredentialInDir(stateDir, conversationID); ok {
				if sidStr, ok := client.NonEmptyTrimmedPtr(rec.SessionID); ok {
					if parsed, err := core.ParseSessionId(sidStr); err == nil {
						resolvedID = parsed
						hasID = true
					}
				}
			}
		}
		if hasID {
			secret := lookupCachedSecretInStateDir(stateDir, conversationID, resolvedID)
			return resolvedID, secret, true
		}
	}

	if ctx.SessionName != "" {
		if parsed, err := core.ParseSessionId(ctx.SessionName); err == nil {
			secret := lookupCachedSecretInStateDir(stateDir, conversationID, parsed)
			return parsed, secret, true
		}
	}
	return core.SessionId{}, "", false
}

// CancelAgySessionWaiters cancels the parked wait listener for the launched agy session.
func CancelAgySessionWaiters(ctx context.Context, cancelCtx PtyCancelContext, conversationID string) int {
	return CancelAgySessionWaitersWithStateDir(ctx, cancelCtx, conversationID, hooks.DefaultAntigravityStateDir())
}

// CancelAgySessionWaitersWithStateDir cancels the parked wait listener using an explicit stateDir.
func CancelAgySessionWaitersWithStateDir(ctx context.Context, cancelCtx PtyCancelContext, conversationID, stateDir string) int {
	sid, secret, ok := ResolveCancelCredentials(cancelCtx, conversationID, stateDir)
	if !ok {
		return 0
	}
	reqCtx, cancel := context.WithTimeout(ctx, cancelHTTPTimeout)
	defer cancel()
	bc := client.FromAddrPort(cancelCtx.BrokerAddr, cancelHTTPTimeout)
	resp, err := bc.CancelWaitersOnExitWithSecret(reqCtx, sid, secret)
	if err != nil || !resp.IsSuccess() {
		return 0
	}
	return resp.Data.Cancelled
}

// RecordPtyExitSurfaceMappingWithStateDir persists the conversation_id observed in agy's exit footer
// into the per-surface, per-workspace mapping under stateDir.
func RecordPtyExitSurfaceMappingWithStateDir(
	cancelCtx PtyCancelContext,
	conversationID string,
	surfaceKey *hooks.SurfaceKey,
	stateDir string,
	nowMs int64,
) bool {
	if surfaceKey == nil || stateDir == "" || conversationID == "" {
		return false
	}
	resolvedSID := cancelCtx.SessionName
	if st, ok := hooks.LoadConversationState(stateDir, conversationID); ok && st != nil {
		if sid, ok := client.NonEmptyTrimmedPtr(st.SessionID); ok {
			resolvedSID = sid
		} else if title, ok := client.NonEmptyTrimmedPtr(st.Title); ok {
			resolvedSID = title
		}
	}
	rec, err := hooks.RecordSurfaceConversationState(
		stateDir,
		*surfaceKey,
		cancelCtx.Workspace,
		conversationID,
		resolvedSID,
		nowMs,
	)
	return err == nil && rec != nil
}
