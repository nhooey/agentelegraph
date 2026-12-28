package core_test

import (
	"slices"
	"strings"
	"testing"

	"github.com/nhooey/agentelegraph/internal/core"
)

func mustSID(t *testing.T, raw string) core.SessionId {
	t.Helper()
	id, err := core.ParseSessionId(raw)
	if err != nil {
		t.Fatalf("ParseSessionId(%q): %v", raw, err)
	}
	return id
}

func makeRoleBindings(t *testing.T, entries map[string][]string) core.RoleBindings {
	t.Helper()
	out := make(core.RoleBindings, len(entries))
	for id, roles := range entries {
		set := make(map[string]struct{}, len(roles))
		for _, r := range roles {
			set[r] = struct{}{}
		}
		out[mustSID(t, id)] = set
	}
	return out
}

func TestPolicyZeroConfigOpenMode(t *testing.T) {
	policy := core.PolicyConfig{}
	if policy.IsEnforced() {
		t.Fatalf("default policy must not be enforced")
	}
	roles := core.RoleBindings{}
	hank := mustSID(t, "hank")
	agnes := mustSID(t, "agnes")
	codex := mustSID(t, "codex-worker-1")

	if err := core.EvaluateDirectSend(policy, roles, hank, agnes); err != nil {
		t.Fatalf("expected open direct send: %v", err)
	}
	if err := core.EvaluateBroadcastSend(policy, roles, hank, []core.SessionId{agnes, codex}); err != nil {
		t.Fatalf("expected open broadcast send: %v", err)
	}
	if err := core.EvaluateBroadcastSend(policy, roles, hank, nil); err != nil {
		t.Fatalf("expected open empty broadcast send: %v", err)
	}
}

func TestPolicyLockdownEnforceTrueWithEmptyGrantsNonDisclosure(t *testing.T) {
	policy := core.PolicyConfig{Enforce: true}
	if !policy.IsEnforced() {
		t.Fatalf("enforce=true must be enforced")
	}
	roles := core.RoleBindings{}
	hank := mustSID(t, "hank")
	vault := mustSID(t, "vault-admin-99")

	err := core.EvaluateDirectSend(policy, roles, hank, vault)
	if !core.HasErrorCode(err, core.ErrCodePolicyDenied) {
		t.Fatalf("expected PolicyDenied, got %v", err)
	}
	if !strings.Contains(err.Error(), "hank") || strings.Contains(err.Error(), "vault-admin-99") {
		t.Fatalf("direct PolicyDenied violated non-disclosure: %q", err.Error())
	}

	bErr := core.EvaluateBroadcastSend(policy, roles, hank, []core.SessionId{vault})
	if !core.HasErrorCode(bErr, core.ErrCodePolicyDenied) || strings.Contains(bErr.Error(), "vault-admin-99") {
		t.Fatalf("broadcast PolicyDenied violated non-disclosure: %v", bErr)
	}
	if err := core.EvaluateBroadcastSend(policy, roles, hank, nil); !core.HasErrorCode(err, core.ErrCodePolicyDenied) {
		t.Fatalf("expected 0-target broadcast probe to fail under lockdown, got %v", err)
	}
}

func TestPolicyRoleGlobOrderIndependenceAndAtomicBroadcast(t *testing.T) {
	roles := makeRoleBindings(t, map[string][]string{
		"hank":    {"coordinator"},
		"agnes":   {"worker", "reviewer"},
		"codex-1": {"worker"},
		"ops-1":   {"ops"},
		"vault":   {"secrets"},
	})
	grants := []core.PolicyGrant{
		{From: []string{"role:coordinator"}, To: []string{"role:worker"}, Broadcast: true},
		{From: []string{"role:coordinator"}, To: []string{"ops-*"}, Broadcast: true},
		{From: []string{"role:coordinator"}, To: []string{"role:secrets"}, Broadcast: false},
		{From: []string{"role:worker"}, To: []string{"role:coordinator"}, Broadcast: false},
		{From: []string{"role:coordinator"}, To: []string{"ephemeral-?"}, Broadcast: false},
		{From: []string{"audit-bot"}, To: []string{"role:reviewer"}, Broadcast: false},
	}
	forward := core.PolicyConfig{Enforce: true, Grants: grants}
	revGrants := slices.Clone(grants)
	slices.Reverse(revGrants)
	reversed := core.PolicyConfig{Enforce: true, Grants: revGrants}

	hank := mustSID(t, "hank")
	agnes := mustSID(t, "agnes")
	codex1 := mustSID(t, "codex-1")
	ops1 := mustSID(t, "ops-1")
	vault := mustSID(t, "vault")
	ephemeral1 := mustSID(t, "ephemeral-1")
	ephemeral12 := mustSID(t, "ephemeral-12")
	spoofRole := mustSID(t, "role:coordinator")

	if err := core.EvaluateDirectSend(forward, roles, hank, ephemeral1); err != nil {
		t.Fatalf("expected role -> glob match: %v", err)
	}
	if err := core.EvaluateDirectSend(forward, roles, hank, ephemeral12); !core.HasErrorCode(err, core.ErrCodePolicyDenied) {
		t.Fatalf("expected ? single-char glob rejection, got %v", err)
	}
	if err := core.EvaluateDirectSend(forward, roles, spoofRole, agnes); !core.HasErrorCode(err, core.ErrCodePolicyDenied) {
		t.Fatalf("literal session named role:coordinator must not match role:coordinator selector")
	}

	// Additive broadcast across two separate grants succeeds.
	if err := core.EvaluateBroadcastSend(forward, roles, hank, []core.SessionId{agnes, codex1, ops1}); err != nil {
		t.Fatalf("expected additive broadcast to succeed: %v", err)
	}
	// Mixed broadcast including vault (direct-only grant) fails atomically without disclosing targets.
	mixedErr := core.EvaluateBroadcastSend(forward, roles, hank, []core.SessionId{agnes, vault, codex1})
	if !core.HasErrorCode(mixedErr, core.ErrCodePolicyDenied) {
		t.Fatalf("expected mixed broadcast denial, got %v", mixedErr)
	}
	for _, secretTarget := range []string{"vault", "agnes", "codex-1"} {
		if strings.Contains(mixedErr.Error(), secretTarget) {
			t.Fatalf("broadcast denial leaked target %q: %s", secretTarget, mixedErr.Error())
		}
	}

	// Order independence across all pairs and subsets.
	peers := []core.SessionId{hank, agnes, codex1, ops1, vault}
	for _, from := range peers {
		for _, to := range peers {
			fOk := core.EvaluateDirectSend(forward, roles, from, to) == nil
			rOk := core.EvaluateDirectSend(reversed, roles, from, to) == nil
			if fOk != rOk {
				t.Fatalf("direct send order-dependence for %s -> %s", from, to)
			}
		}
	}
}

func TestPolicyFederatedNoRoleInheritance(t *testing.T) {
	laptop1, _ := core.ParseNodeId("laptop-1")
	laptop2, _ := core.ParseNodeId("laptop-2")
	roles := makeRoleBindings(t, map[string][]string{
		"hank":           {"coordinator"},
		"hank@laptop-1":  {"coordinator"},
		"agnes":          {"worker"},
		"agnes@laptop-2": {"worker"},
		"vault-admin":    {"secrets"},
	})
	policy := core.PolicyConfig{
		Grants: []core.PolicyGrant{
			{From: []string{"role:coordinator"}, To: []string{"role:secrets"}},
			{From: []string{"role:coordinator"}, To: []string{"role:worker"}},
			{From: []string{"hank@laptop-1"}, To: []string{"role:worker"}},
			{From: []string{"role:coordinator"}, To: []string{"ops-*@laptop-2"}},
		},
	}

	hank := mustSID(t, "hank")
	agnes := mustSID(t, "agnes")
	ops1 := mustSID(t, "ops-1")
	vault := mustSID(t, "vault-admin")

	if err := core.EvaluateFederatedDirectSend(policy, roles, hank, laptop1, agnes); err != nil {
		t.Fatalf("expected qualified remote sender -> local role to pass: %v", err)
	}
	err := core.EvaluateFederatedDirectSend(policy, roles, hank, laptop1, vault)
	if !core.HasErrorCode(err, core.ErrCodePolicyDenied) || strings.Contains(err.Error(), "vault-admin") {
		t.Fatalf("remote sender must never inherit local role:coordinator: %v", err)
	}
	if err := core.EvaluateOutboundFederatedSend(policy, roles, hank, ops1, laptop2); err != nil {
		t.Fatalf("expected outbound local role -> remote glob to pass: %v", err)
	}
	outErr := core.EvaluateOutboundFederatedSend(policy, roles, hank, agnes, laptop2)
	if !core.HasErrorCode(outErr, core.ErrCodePolicyDenied) || strings.Contains(outErr.Error(), "agnes") {
		t.Fatalf("remote target must never match local role:worker: %v", outErr)
	}
}
