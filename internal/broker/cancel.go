package broker

import (
	"context"

	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/eventlog"
)

// BeginShutdown signals graceful broker shutdown/restart, immediately unblocking all parked
// wait listeners with broker_restarting: true.
func (s *BrokerService) BeginShutdown() int {
	s.shuttingDown.Store(true)
	s.shutdownCancel()
	return s.hub.CancelAllWaiters()
}

// IsShuttingDown reports whether graceful broker shutdown has been initiated.
func (s *BrokerService) IsShuttingDown() bool {
	return s.shuttingDown.Load() || s.shutdownCtx.Err() != nil
}

// Shutdown signals shutdown, cancels all parked waiters, drains wake tasks, and closes
// the configured EventDispatcher.
func (s *BrokerService) Shutdown(ctx context.Context) error {
	s.BeginShutdown()
	wakeErr := s.wakeRunner.Shutdown(ctx)
	var dispErr error
	if s.eventDispatcher != nil {
		dispErr = s.eventDispatcher.Close(ctx)
	}
	if wakeErr != nil {
		return wakeErr
	}
	return dispErr
}

// ActiveWaiterCount returns the number of currently parked general wait listeners.
func (s *BrokerService) ActiveWaiterCount() int {
	return s.hub.ActiveWaiterCount()
}

// CancelWaiter cancels the active wait listener and any scoped reply waiters for sessionID.
func (s *BrokerService) CancelWaiter(sessionID core.SessionId) bool {
	return s.hub.CancelWaiter(sessionID)
}

// CancelWaiterAndMarkExited cancels any active waiter and push subscriber for sessionID,
// then marks the session cleanly exited when no other active listener remains.
func (s *BrokerService) CancelWaiterAndMarkExited(ctx context.Context, sessionID core.SessionId) (bool, error) {
	now, err := s.clock.NowMs()
	if err != nil {
		return false, wrapError(err)
	}
	var exitedRec *core.SessionRecord

	s.storeMu.Lock()
	s.channels.Unregister(sessionID)
	cancelled := s.hub.CancelWaiter(sessionID)
	if !s.HasActiveListener(sessionID) {
		rec, getErr := s.store.GetSession(sessionID)
		if getErr != nil {
			s.storeMu.Unlock()
			return false, wrapError(getErr)
		}
		exited, markErr := s.store.MarkSessionExited(sessionID, now)
		if markErr != nil {
			s.storeMu.Unlock()
			return false, wrapError(markErr)
		}
		if exited && rec != nil {
			cp := rec.Clone()
			exitedRec = &cp
		}
	}
	s.storeMu.Unlock()

	if exitedRec != nil && exitedRec.SessionEpoch >= 1 {
		env, buildErr := s.eventBuilder.SessionExited(eventlog.SessionExitedData{
			SessionID:    sessionID.String(),
			SessionEpoch: exitedRec.SessionEpoch,
			Reason:       "graceful",
		})
		s.emitEnvelope(ctx, env, buildErr)
	}
	return cancelled, nil
}

// CancelWaiterAuthorized verifies session ownership via sessionSecret, then cancels any
// active waiter for sessionID (and marks the session cleanly exited when cleanExit is true).
func (s *BrokerService) CancelWaiterAuthorized(
	ctx context.Context,
	sessionID core.SessionId,
	sessionSecret *string,
	cleanExit bool,
) (bool, error) {
	rawID := sessionID.String()
	verified, err := s.ResolveAuthorizedSession(nil, &rawID, sessionSecret)
	if err != nil {
		return false, err
	}
	if cleanExit {
		return s.CancelWaiterAndMarkExited(ctx, verified)
	}
	return s.CancelWaiter(verified), nil
}

// CancelAllWaiters cancels all active wait listeners and scoped reply waiters across all sessions.
func (s *BrokerService) CancelAllWaiters() int {
	return s.hub.CancelAllWaiters()
}
