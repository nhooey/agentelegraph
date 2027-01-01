package broker

import (
	"context"
	"math"
	"time"

	"github.com/nhooey/agentelegraph/internal/channels"
	"github.com/nhooey/agentelegraph/internal/core"
	"github.com/nhooey/agentelegraph/internal/core/query"
)

// Wait blocks for unread messages for the authorized session (supporting 0 drain, > 0 bounded,
// and -1 unbounded timeouts), returning the resolved SessionId alongside the response envelope.
func (s *BrokerService) Wait(
	ctx context.Context,
	params WaitForMessageParams,
	bound *SessionBinding,
	notifier channels.MCPNotifier,
) (core.SessionId, query.CommandEnvelope[WaitForMessageResponse], error) {
	return s.WaitWithOnBind(ctx, params, bound, notifier, nil, nil)
}

// WaitWithOnBind invokes onBind(sessionID, sessionEpoch) as soon as the acting session is
// authorized/registered — strictly before parking in WakeupHub.
func (s *BrokerService) WaitWithOnBind(
	ctx context.Context,
	params WaitForMessageParams,
	bound *SessionBinding,
	notifier channels.MCPNotifier,
	mcpSessionID *string,
	onBind func(core.SessionId, uint64),
) (core.SessionId, query.CommandEnvelope[WaitForMessageResponse], error) {
	return s.waitInner(ctx, params, bound, notifier, mcpSessionID, false, onBind)
}

// WaitHTTP is the HTTP variant of Wait that preserves structured body fields on delivered items.
func (s *BrokerService) WaitHTTP(
	ctx context.Context,
	params WaitForMessageParams,
) (core.SessionId, query.CommandEnvelope[WaitForMessageResponse], error) {
	return s.waitInner(ctx, params, nil, nil, nil, true, nil)
}

func (s *BrokerService) waitInner(
	ctx context.Context,
	params WaitForMessageParams,
	bound *SessionBinding,
	notifier channels.MCPNotifier,
	mcpSessionID *string,
	preserveBody bool,
	onBind func(core.SessionId, uint64),
) (core.SessionId, query.CommandEnvelope[WaitForMessageResponse], error) {
	if ctx == nil {
		ctx = context.Background()
	}

	var sessionID core.SessionId
	var sessionEpoch uint64
	var echoRendered bool
	var autoSecret *string

	plan := PlanWaitAuth(bound, params)
	switch plan.Kind {
	case WaitAuthBound:
		var err error
		sessionID, sessionEpoch, err = s.ResolveAuthorizedSessionWithEpoch(bound, params.SessionID, params.SessionSecret)
		if err != nil {
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
		}
		echoRendered, err = s.echoRenderedFor(&sessionID)
		if err != nil {
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
		}

	case WaitAuthAutoRegister:
		vendor := ""
		if params.Vendor != nil {
			vendor = *params.Vendor
		}
		workspace := ""
		if params.Workspace != nil {
			workspace = *params.Workspace
		}
		reg, err := s.RegisterWithAwarenessMode(
			ctx,
			RegisterParams{
				SessionID:   params.SessionID,
				Vendor:      vendor,
				Workspace:   workspace,
				Description: params.Description,
				Mode:        params.Mode,
			},
			nil,
			notifier,
			mcpSessionID,
			false,
		)
		if err != nil {
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
		}
		sessionID = reg.Data.Session.SessionID
		sessionEpoch = reg.Data.Session.SessionEpoch
		echoRendered = reg.Data.EchoRendered
		sec := reg.Data.SessionSecret
		autoSecret = &sec

	case WaitAuthAuthenticateOrRecover:
		sid, epoch, err := s.ResolveAuthorizedSessionWithEpoch(nil, params.SessionID, params.SessionSecret)
		if err == nil {
			sessionID = sid
			sessionEpoch = epoch
			echoRendered, err = s.echoRenderedFor(&sessionID)
			if err != nil {
				return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
			}
		} else if plan.CanRecoverMissing && core.HasErrorCode(err, core.ErrCodeUnauthorizedSession) && nonBlank(params.SessionID) {
			missingID, parseErr := core.ParseSessionId(*params.SessionID)
			if parseErr != nil {
				return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
			}
			s.storeMu.Lock()
			existing, getErr := s.store.GetSession(missingID)
			s.storeMu.Unlock()
			if getErr != nil {
				return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, wrapError(getErr)
			}
			if existing != nil {
				return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
			}
			vendor := ""
			if params.Vendor != nil {
				vendor = *params.Vendor
			}
			workspace := ""
			if params.Workspace != nil {
				workspace = *params.Workspace
			}
			rawMissing := missingID.String()
			reg, regErr := s.RegisterWithAwarenessMode(
				ctx,
				RegisterParams{
					SessionID:     &rawMissing,
					Vendor:        vendor,
					Workspace:     workspace,
					Description:   params.Description,
					SessionSecret: params.SessionSecret,
					Mode:          params.Mode,
				},
				nil,
				notifier,
				mcpSessionID,
				false,
			)
			if regErr != nil {
				return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, regErr
			}
			sessionID = reg.Data.Session.SessionID
			sessionEpoch = reg.Data.Session.SessionEpoch
			echoRendered = reg.Data.EchoRendered
			sec := reg.Data.SessionSecret
			autoSecret = &sec
		} else {
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
		}
	}

	if onBind != nil {
		onBind(sessionID, sessionEpoch)
	}

	effectiveTimeout, err := resolveWaitTimeout(params.TimeoutSeconds, s.sessionsConfig.MaxWaitSeconds)
	if err != nil {
		return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
	}

	if s.IsShuttingDown() {
		now, nowErr := s.clock.NowMs()
		if nowErr != nil {
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, wrapError(nowErr)
		}
		resp := WaitOutcome{Kind: WaitOutcomeBrokerRestarting}.IntoResponse(s.display, echoRendered, preserveBody, autoSecret, now)
		return sessionID, query.NewCommandEnvelope(resp), nil
	}
	if ctx.Err() != nil {
		now, nowErr := s.clock.NowMs()
		if nowErr != nil {
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, wrapError(nowErr)
		}
		resp := WaitOutcome{Kind: WaitOutcomeCancelled}.IntoResponse(s.display, echoRendered, preserveBody, autoSecret, now)
		return sessionID, query.NewCommandEnvelope(resp), nil
	}

	waiter := s.hub.RegisterWaiterWithOwner(sessionID, mcpSessionID)
	var deadlineCh <-chan time.Time
	var timer *time.Timer
	if effectiveTimeout != nil {
		if *effectiveTimeout == 0 {
			// Immediate drain mode: drain once, and if empty return timed_out immediately.
		} else {
			timer = time.NewTimer(*effectiveTimeout)
			deadlineCh = timer.C
			defer timer.Stop()
		}
	}

	heartbeat := time.NewTicker(waitHeartbeatInterval(s.sessionsConfig.TTLSeconds))
	defer heartbeat.Stop()

	var outcome WaitOutcome
	for {
		if s.IsShuttingDown() {
			outcome = WaitOutcome{Kind: WaitOutcomeBrokerRestarting}
			break
		}
		if ctx.Err() != nil || waiter.IsCancelled() {
			outcome = WaitOutcome{Kind: WaitOutcomeCancelled}
			break
		}

		now, nowErr := s.clock.NowMs()
		if nowErr != nil {
			waiter.Close()
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, wrapError(nowErr)
		}

		s.storeMu.Lock()
		if s.IsShuttingDown() {
			s.storeMu.Unlock()
			outcome = WaitOutcome{Kind: WaitOutcomeBrokerRestarting}
			break
		}
		if ctx.Err() != nil || waiter.IsCancelled() {
			s.storeMu.Unlock()
			outcome = WaitOutcome{Kind: WaitOutcomeCancelled}
			break
		}
		drained, drainErr := s.store.DrainUnread(sessionID, now, s.redeliveryPolicy())
		s.storeMu.Unlock()
		if drainErr != nil {
			waiter.Close()
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, wrapError(drainErr)
		}

		if len(drained) > 0 {
			s.hub.NotifyDelivery(sessionID)
			for _, msg := range drained {
				s.emitDeliveredEvent(ctx, msg)
				s.maybePublishFederatedDeliveryReceipt(ctx, msg)
			}
			outcome = WaitOutcome{Kind: WaitOutcomeDelivered, Messages: drained}
			break
		}

		// Zero timeout is an immediate non-blocking drain.
		if effectiveTimeout != nil && *effectiveTimeout == 0 {
			outcome = WaitOutcome{Kind: WaitOutcomeTimedOut}
			break
		}

		select {
		case <-s.shutdownCtx.Done():
			outcome = WaitOutcome{Kind: WaitOutcomeBrokerRestarting}
		case <-ctx.Done():
			outcome = WaitOutcome{Kind: WaitOutcomeCancelled}
		case <-waiter.CancelCh():
			if s.IsShuttingDown() {
				outcome = WaitOutcome{Kind: WaitOutcomeBrokerRestarting}
			} else {
				outcome = WaitOutcome{Kind: WaitOutcomeCancelled}
			}
		case <-deadlineCh:
			outcome = WaitOutcome{Kind: WaitOutcomeTimedOut}
		case <-waiter.NotifyCh():
			continue
		case <-heartbeat.C:
			continue
		}
		break
	}

	waiter.Close()

	finishedNow, err := s.clock.NowMs()
	if err != nil {
		return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, wrapError(err)
	}
	var awareness *query.CallerAwareness
	switch outcome.Kind {
	case WaitOutcomeDelivered:
		awareness, err = s.takeCallerAwareness(ctx, sessionID, finishedNow, true)
		if err != nil {
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
		}
	case WaitOutcomeTimedOut:
		awareness, err = s.ComputeCallerAwareness(sessionID, finishedNow)
		if err != nil {
			return core.SessionId{}, query.CommandEnvelope[WaitForMessageResponse]{}, err
		}
	}

	resp := outcome.IntoResponse(s.display, echoRendered, preserveBody, autoSecret, finishedNow)
	resp.Rendered = s.attachAwarenessFooter(resp.Rendered, awareness)
	return sessionID, query.NewCommandEnvelopeWithAwareness(resp, awareness), nil
}

const maxDurationSeconds = uint64(math.MaxInt64) / uint64(time.Second)

func saturatingDurationSeconds(seconds uint64) time.Duration {
	if seconds > maxDurationSeconds {
		return time.Duration(math.MaxInt64)
	}
	return time.Duration(seconds) * time.Second
}

func resolveWaitTimeout(requestedSeconds *int64, maxWaitSeconds uint64) (*time.Duration, error) {
	var requested *time.Duration
	if requestedSeconds != nil && *requestedSeconds != -1 {
		if *requestedSeconds < -1 {
			return nil, newInvalidTimeoutError(*requestedSeconds)
		}
		d := saturatingDurationSeconds(uint64(*requestedSeconds))
		requested = &d
	}

	var capDur *time.Duration
	if maxWaitSeconds > 0 {
		d := saturatingDurationSeconds(maxWaitSeconds)
		capDur = &d
	}

	switch {
	case requested != nil && capDur != nil:
		effective := min(*requested, *capDur)
		return &effective, nil
	case requested != nil:
		return requested, nil
	case capDur != nil:
		return capDur, nil
	default:
		return nil, nil
	}
}

func waitHeartbeatInterval(ttlSeconds uint64) time.Duration {
	if ttlSeconds >= 600 {
		return 300 * time.Second
	}
	halfTTLMs := (ttlSeconds * 1000) / 2
	if halfTTLMs < 250 {
		halfTTLMs = 250
	}
	return time.Duration(halfTTLMs) * time.Millisecond
}
