package core

import (
	"fmt"
	"strings"
)

// RoleSelectorPrefix distinguishes role selectors ("role:<name>") from literal session IDs or globs.
const RoleSelectorPrefix = "role:"

// RoleBindings maps permanent identity SessionIds to their assigned role names.
type RoleBindings map[SessionId]map[string]struct{}

// PolicyConfig holds declarative additive-only messaging policy configuration under `policy`.
type PolicyConfig struct {
	Enforce bool          `yaml:"enforce" json:"enforce"`
	Grants  []PolicyGrant `yaml:"grants" json:"grants"`
}

// IsEnforced reports whether strict default-deny grant enforcement is active.
func (p PolicyConfig) IsEnforced() bool {
	return p.Enforce || len(p.Grants) > 0
}

// PolicyGrant is a single purely additive messaging grant under `policy.grants`.
type PolicyGrant struct {
	From      []string `yaml:"from" json:"from"`
	To        []string `yaml:"to" json:"to"`
	Broadcast bool     `yaml:"broadcast" json:"broadcast"`
}

// ValidateRoleName validates a bare role name declared in sessions.identities.<id>.roles
// or after "role:" in a grant selector.
func ValidateRoleName(name string) error {
	if name == "" {
		return fmt.Errorf("role name must not be empty")
	}
	if strings.HasPrefix(name, RoleSelectorPrefix) {
		return fmt.Errorf("role name must not include a leading `role:` prefix")
	}
	if containsWhitespace(name) || containsControl(name) {
		return fmt.Errorf("role name must not contain whitespace or control characters")
	}
	if strings.ContainsAny(name, "*?") {
		return fmt.Errorf("role name must not contain wildcard characters (`*` or `?`)")
	}
	return nil
}

// ValidatePolicySelector validates a single `from` or `to` selector in a PolicyGrant.
func ValidatePolicySelector(selector string) error {
	if strings.TrimSpace(selector) == "" {
		return fmt.Errorf("selector must not be empty")
	}
	if strings.HasPrefix(strings.TrimLeft(selector, " \t\n\r"), RoleSelectorPrefix) {
		if selector != strings.TrimSpace(selector) {
			return fmt.Errorf("`role:` selector must not have leading or trailing whitespace")
		}
		roleName := strings.TrimPrefix(selector, RoleSelectorPrefix)
		return ValidateRoleName(roleName)
	}
	return nil
}

func selectorMatches(selector string, sessionID SessionId, roles RoleBindings) bool {
	if roleName, isRole := strings.CutPrefix(selector, RoleSelectorPrefix); isRole {
		if roles == nil {
			return false
		}
		assigned, ok := roles[sessionID]
		if !ok {
			return false
		}
		_, hasRole := assigned[roleName]
		return hasRole
	}
	return GlobMatch(selector, sessionID.String())
}

func anySelectorMatches(selectors []string, sessionID SessionId, roles RoleBindings) bool {
	for _, selector := range selectors {
		if selectorMatches(selector, sessionID, roles) {
			return true
		}
	}
	return false
}

func grantMatchesPair(grant PolicyGrant, from, to SessionId, fromRoles, toRoles RoleBindings) bool {
	return anySelectorMatches(grant.From, from, fromRoles) &&
		anySelectorMatches(grant.To, to, toRoles)
}

func evaluateDirectSendWithRoles(policy PolicyConfig, fromRoles, toRoles RoleBindings, from, to SessionId) error {
	if !policy.IsEnforced() {
		return nil
	}
	for _, grant := range policy.Grants {
		if grantMatchesPair(grant, from, to, fromRoles, toRoles) {
			return nil
		}
	}
	return &DomainError{
		Code:        ErrCodePolicyDenied,
		FromSession: from,
		Message:     fmt.Sprintf("policy denied for session %q: direct send denied by messaging policy (no matching grant)", from),
	}
}

// EvaluateDirectSend evaluates whether from is allowed to send a direct message to to.
// Denied errors intentionally omit `to` so policy diagnostics never disclose unauthorized target IDs.
func EvaluateDirectSend(policy PolicyConfig, roles RoleBindings, from, to SessionId) error {
	return evaluateDirectSendWithRoles(policy, roles, roles, from, to)
}

// EvaluateFederatedDirectSend evaluates authoritative destination-side policy for an inbound
// federated message from remote `fromSession@fromNode` to `toLocalSession`.
// Remote senders never inherit or match local `role:<name>` bindings.
func EvaluateFederatedDirectSend(policy PolicyConfig, roles RoleBindings, fromSession SessionId, fromNode NodeId, toLocalSession SessionId) error {
	canonicalFrom, err := QualifiedSessionId(fromSession, fromNode)
	if err != nil {
		return err
	}
	return evaluateDirectSendWithRoles(policy, nil, roles, canonicalFrom, toLocalSession)
}

// EvaluateOutboundFederatedSend evaluates sender-side policy on the origin node for an outbound
// federated message from `fromLocalSession` to remote `toRemoteSession@toNode`.
// Remote targets never match local `role:<name>` bindings.
func EvaluateOutboundFederatedSend(policy PolicyConfig, roles RoleBindings, fromLocalSession, toRemoteSession SessionId, toNode NodeId) error {
	canonicalTo, err := QualifiedSessionId(toRemoteSession, toNode)
	if err != nil {
		return err
	}
	return evaluateDirectSendWithRoles(policy, roles, nil, fromLocalSession, canonicalTo)
}

// EvaluateBroadcastSend evaluates whether from is allowed to broadcast (`to_filter`, including
// `dry_run: true`) to every matched target in recipients atomically without disclosing
// unauthorized target IDs.
func EvaluateBroadcastSend(policy PolicyConfig, roles RoleBindings, from SessionId, recipients []SessionId) error {
	if !policy.IsEnforced() {
		return nil
	}
	senderHasBroadcastGrant := false
	for _, grant := range policy.Grants {
		if grant.Broadcast && anySelectorMatches(grant.From, from, roles) {
			senderHasBroadcastGrant = true
			break
		}
	}
	if !senderHasBroadcastGrant {
		return &DomainError{
			Code:        ErrCodePolicyDenied,
			FromSession: from,
			Message:     fmt.Sprintf("policy denied for session %q: broadcast (`to_filter`) denied by messaging policy (no `broadcast: true` grant matches sender)", from),
		}
	}
	for _, recipient := range recipients {
		covered := false
		for _, grant := range policy.Grants {
			if grant.Broadcast && grantMatchesPair(grant, from, recipient, roles, roles) {
				covered = true
				break
			}
		}
		if !covered {
			return &DomainError{
				Code:        ErrCodePolicyDenied,
				FromSession: from,
				Message:     fmt.Sprintf("policy denied for session %q: broadcast (`to_filter`) denied by messaging policy (one or more matched recipients are not covered by a `broadcast: true` grant; zero messages enqueued)", from),
			}
		}
	}
	return nil
}
