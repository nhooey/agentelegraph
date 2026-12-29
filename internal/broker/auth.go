package broker

import (
	"strings"

	"github.com/nhooey/agentelegraph/internal/core"
)

// WaitAuthPlanKind classifies how wait authenticates or auto-registers the caller.
type WaitAuthPlanKind string

const (
	WaitAuthBound                 WaitAuthPlanKind = "bound"
	WaitAuthAutoRegister          WaitAuthPlanKind = "auto_register"
	WaitAuthAuthenticateOrRecover WaitAuthPlanKind = "authenticate_or_recover"
)

// WaitAuthPlan is the explicit authentication/auto-registration plan for BrokerService.Wait.
type WaitAuthPlan struct {
	Kind              WaitAuthPlanKind
	CanRecoverMissing bool
}

// PlanWaitAuth classifies how BrokerService.Wait should authenticate or auto-register the caller.
func PlanWaitAuth(bound *SessionBinding, params WaitForMessageParams) WaitAuthPlan {
	if bound != nil {
		return WaitAuthPlan{Kind: WaitAuthBound}
	}
	hasRegMeta := nonBlank(params.SessionID) && nonBlank(params.Vendor) && nonBlank(params.Workspace)
	hasSecret := nonBlank(params.SessionSecret)
	if !hasSecret && hasRegMeta {
		return WaitAuthPlan{Kind: WaitAuthAutoRegister}
	}
	return WaitAuthPlan{
		Kind:              WaitAuthAuthenticateOrRecover,
		CanRecoverMissing: hasRegMeta,
	}
}

func nonBlank(p *string) bool {
	return p != nil && strings.TrimSpace(*p) != ""
}

// ResolveAuthorizedSessionWithEpoch resolves and authorizes the acting session and its active epoch.
func (s *BrokerService) ResolveAuthorizedSessionWithEpoch(
	bound *SessionBinding,
	requested *string,
	providedSecret *string,
) (core.SessionId, uint64, error) {
	if bound != nil {
		if !nonBlank(requested) {
			s.storeMu.Lock()
			rec, err := s.store.GetSession(bound.SessionID)
			s.storeMu.Unlock()
			if err != nil {
				return core.SessionId{}, 0, wrapError(err)
			}
			if rec != nil && rec.SessionEpoch == bound.SessionEpoch {
				return bound.SessionID, bound.SessionEpoch, nil
			}
			return core.SessionId{}, 0, newUnauthorizedSessionError(bound.SessionID)
		}

		parsed, err := core.ParseSessionId(*requested)
		if err != nil {
			return core.SessionId{}, 0, wrapError(err)
		}
		if parsed == bound.SessionID {
			s.storeMu.Lock()
			rec, err := s.store.GetSession(bound.SessionID)
			s.storeMu.Unlock()
			if err != nil {
				return core.SessionId{}, 0, wrapError(err)
			}
			if rec != nil && rec.SessionEpoch == bound.SessionEpoch {
				return parsed, bound.SessionEpoch, nil
			}
			return core.SessionId{}, 0, newUnauthorizedSessionError(parsed)
		}

		// Allow switching a bound connection to another session only with a valid session_secret.
		if nonBlank(providedSecret) {
			secret, err := core.ParseSessionSecret(*providedSecret)
			if err != nil {
				return core.SessionId{}, 0, wrapError(err)
			}
			s.storeMu.Lock()
			ok, err := s.store.VerifySessionSecret(parsed, secret)
			var rec *core.SessionRecord
			if err == nil && ok {
				rec, err = s.store.GetSession(parsed)
			}
			s.storeMu.Unlock()
			if err != nil {
				return core.SessionId{}, 0, wrapError(err)
			}
			if ok && rec != nil {
				return parsed, rec.SessionEpoch, nil
			}
		}
		return core.SessionId{}, 0, newUnauthorizedSessionError(parsed)
	}

	if !nonBlank(requested) {
		return core.SessionId{}, 0, newSessionNotBoundError()
	}
	parsed, err := core.ParseSessionId(*requested)
	if err != nil {
		return core.SessionId{}, 0, wrapError(err)
	}
	if !nonBlank(providedSecret) {
		return core.SessionId{}, 0, newSessionNotBoundError()
	}
	secret, err := core.ParseSessionSecret(*providedSecret)
	if err != nil {
		return core.SessionId{}, 0, wrapError(err)
	}

	s.storeMu.Lock()
	ok, err := s.store.VerifySessionSecret(parsed, secret)
	var rec *core.SessionRecord
	if err == nil && ok {
		rec, err = s.store.GetSession(parsed)
	}
	s.storeMu.Unlock()
	if err != nil {
		return core.SessionId{}, 0, wrapError(err)
	}
	if ok && rec != nil {
		return parsed, rec.SessionEpoch, nil
	}
	return core.SessionId{}, 0, newUnauthorizedSessionError(parsed)
}

// ResolveAuthorizedSession resolves and authorizes the acting session ID.
func (s *BrokerService) ResolveAuthorizedSession(
	bound *SessionBinding,
	requested *string,
	providedSecret *string,
) (core.SessionId, error) {
	sid, _, err := s.ResolveAuthorizedSessionWithEpoch(bound, requested, providedSecret)
	return sid, err
}
