//! Pure functional additive-only messaging grants and role-based policy evaluation.
//!
//! Modeled after Tailscale Grants (*RBAC like it was meant to be*):
//! - Zero-config ergonomics: when `policy.grants` is empty and `policy.enforce` is `false`,
//!   policy enforcement is inactive so unconfigured interactive sessions remain open.
//! - Strict default-deny + purely additive grants: once `policy.grants` is non-empty or
//!   `policy.enforce` is `true`, there are no `deny` rules and evaluation is 100%
//!   order-independent with zero shadow rules or precedence traps.
//! - Virtualized both sides: every `from` and `to` selector matches either a permanent
//!   identity role (`role:<name>`) or a case-sensitive session ID / `*` / `?` glob via
//!   [`crate::core::filter::glob_match`].
//! - Non-disclosure: denied errors return [`DomainError::PolicyDenied`] without revealing
//!   unauthorized peer session IDs.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::core::filter::glob_match;
use crate::core::model::{DomainError, NodeId, PeerAddress, SessionId};

/// Prefix distinguishing role selectors (`role:<name>`) from literal session IDs or globs.
pub const ROLE_SELECTOR_PREFIX: &str = "role:";

/// Deterministic mapping from permanent identity `SessionId` to its assigned role names.
pub type RoleBindings = BTreeMap<SessionId, BTreeSet<String>>;

/// Declarative additive-only messaging policy configuration under `policy`.
///
/// When `grants` is empty and `enforce` is `false` (the shipped default), policy enforcement
/// is inactive so zero-config interactive sessions stay open. When `grants` is non-empty or
/// `enforce` is `true`, evaluation is strictly default-deny with purely additive grants.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyConfig {
    /// Enables strict default-deny enforcement even when `grants` is empty (deny-all lock-down).
    #[serde(default)]
    pub enforce: bool,
    /// Purely additive messaging grants connecting `from` selectors to `to` selectors.
    #[serde(default)]
    pub grants: Vec<PolicyGrant>,
}

impl PolicyConfig {
    /// Returns `true` when strict default-deny grant enforcement is active.
    #[must_use]
    pub fn is_enforced(&self) -> bool {
        self.enforce || !self.grants.is_empty()
    }
}

/// Single purely additive messaging grant under `policy.grants`.
///
/// Each selector in `from` and `to` is either `role:<name>` (matching any permanent identity
/// declaring `<name>` in `sessions.identities.<id>.roles`) or a case-sensitive session ID /
/// `*` / `?` glob pattern.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyGrant {
    /// Non-empty list of sender selectors (`role:<name>` or session ID / glob pattern).
    #[schemars(length(min = 1))]
    pub from: Vec<String>,
    /// Non-empty list of recipient selectors (`role:<name>` or session ID / glob pattern).
    #[schemars(length(min = 1))]
    pub to: Vec<String>,
    /// Grants `to_filter` broadcast capability (including `dry_run: true`) for matched pairs (defaults to `false`).
    #[serde(default)]
    pub broadcast: bool,
}

/// Validates a bare role name declared in `sessions.identities.<id>.roles` or after `role:` in a grant selector.
pub fn validate_role_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("role name must not be empty");
    }
    if name.starts_with(ROLE_SELECTOR_PREFIX) {
        return Err("role name must not include a leading `role:` prefix");
    }
    if name.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err("role name must not contain whitespace or control characters");
    }
    if name.contains('*') || name.contains('?') {
        return Err("role name must not contain wildcard characters (`*` or `?`)");
    }
    Ok(())
}

/// Validates a single `from` or `to` selector in a [`PolicyGrant`].
pub fn validate_policy_selector(selector: &str) -> Result<(), &'static str> {
    if selector.trim().is_empty() {
        return Err("selector must not be empty");
    }
    if selector.trim_start().starts_with(ROLE_SELECTOR_PREFIX) {
        if selector != selector.trim() {
            return Err("`role:` selector must not have leading or trailing whitespace");
        }
        let role_name = selector
            .strip_prefix(ROLE_SELECTOR_PREFIX)
            .unwrap_or_default();
        return validate_role_name(role_name);
    }
    Ok(())
}

fn selector_matches(selector: &str, session_id: &SessionId, roles: Option<&RoleBindings>) -> bool {
    if let Some(role_name) = selector.strip_prefix(ROLE_SELECTOR_PREFIX) {
        roles
            .and_then(|bindings| bindings.get(session_id))
            .is_some_and(|assigned| assigned.contains(role_name))
    } else {
        glob_match(selector, session_id.as_str())
    }
}

fn any_selector_matches(
    selectors: &[String],
    session_id: &SessionId,
    roles: Option<&RoleBindings>,
) -> bool {
    selectors
        .iter()
        .any(|selector| selector_matches(selector, session_id, roles))
}

fn grant_matches_pair(
    grant: &PolicyGrant,
    from: &SessionId,
    to: &SessionId,
    from_roles: Option<&RoleBindings>,
    to_roles: Option<&RoleBindings>,
) -> bool {
    any_selector_matches(&grant.from, from, from_roles)
        && any_selector_matches(&grant.to, to, to_roles)
}

fn evaluate_direct_send_with_roles(
    policy: &PolicyConfig,
    from_roles: Option<&RoleBindings>,
    to_roles: Option<&RoleBindings>,
    from: &SessionId,
    to: &SessionId,
) -> Result<(), DomainError> {
    if !policy.is_enforced() {
        return Ok(());
    }

    if policy
        .grants
        .iter()
        .any(|grant| grant_matches_pair(grant, from, to, from_roles, to_roles))
    {
        return Ok(());
    }

    Err(DomainError::PolicyDenied {
        from_session: from.clone(),
        reason: "direct send denied by messaging policy (no matching grant)".to_owned(),
    })
}

/// Evaluates whether `from` is allowed to send a direct message to `to`.
///
/// - When `!policy.is_enforced()` (`grants.is_empty() && !enforce`), all direct sends are allowed.
/// - Otherwise, evaluation is strictly default-deny and order-independent: allowed iff at least
///   one grant in `policy.grants` matches both `from` and `to`.
///
/// Denied errors intentionally omit `to` so policy diagnostics never disclose unauthorized target IDs.
pub fn evaluate_direct_send(
    policy: &PolicyConfig,
    roles: &RoleBindings,
    from: &SessionId,
    to: &SessionId,
) -> Result<(), DomainError> {
    evaluate_direct_send_with_roles(policy, Some(roles), Some(roles), from, to)
}

/// Evaluates authoritative destination-side messaging policy for an inbound federated direct
/// message from remote `from_session@from_node` to `to_local_session`.
///
/// Forms the canonical qualified sender identity `"<from_session>@<from_node>"`, guarantees that
/// remote senders never inherit or match local `role:<name>` bindings (even if a local static
/// identity shares the same bare or qualified name), and evaluates `to_local_session` against
/// local `role:<name>`, exact IDs, and glob selectors with strict default-deny, order-independent,
/// non-disclosing semantics.
///
/// # Errors
///
/// Returns [`DomainError::InvalidSessionId`] when `from_session` already contains `'@'` or the
/// qualified `"<from_session>@<from_node>"` exceeds [`SessionId::MAX_LEN`], or
/// [`DomainError::PolicyDenied`] when policy is enforced and no grant matches.
pub fn evaluate_federated_direct_send(
    policy: &PolicyConfig,
    roles: &RoleBindings,
    from_session: &SessionId,
    from_node: &NodeId,
    to_local_session: &SessionId,
) -> Result<(), DomainError> {
    let canonical_from = PeerAddress::qualified_session_id(from_session, from_node)?;
    evaluate_direct_send_with_roles(policy, None, Some(roles), &canonical_from, to_local_session)
}

/// Evaluates sender-side messaging policy on the origin node for an outbound federated direct
/// message from `from_local_session` to remote `to_remote_session@to_node`.
///
/// Evaluates `from_local_session` against local `role:<name>`, exact IDs, and globs while
/// ensuring the remote target `"<to_remote_session>@<to_node>"` only matches explicit IDs/globs
/// (never local `role:<name>` bindings).
///
/// # Errors
///
/// Returns [`DomainError::InvalidSessionId`] when `to_remote_session` already contains `'@'` or
/// the qualified `"<to_remote_session>@<to_node>"` exceeds [`SessionId::MAX_LEN`], or
/// [`DomainError::PolicyDenied`] when policy is enforced and no grant matches.
pub fn evaluate_outbound_federated_send(
    policy: &PolicyConfig,
    roles: &RoleBindings,
    from_local_session: &SessionId,
    to_remote_session: &SessionId,
    to_node: &NodeId,
) -> Result<(), DomainError> {
    let canonical_to = PeerAddress::qualified_session_id(to_remote_session, to_node)?;
    evaluate_direct_send_with_roles(policy, Some(roles), None, from_local_session, &canonical_to)
}

/// Evaluates whether `from` is allowed to broadcast (`to_filter`, including `dry_run: true`)
/// to every matched target in `recipients`.
///
/// - When `!policy.is_enforced()` (`grants.is_empty() && !enforce`), all broadcasts are allowed.
/// - Otherwise, evaluation is strictly default-deny and order-independent:
///   1. At least one grant with `broadcast: true` must match `from` (preventing unauthorized
///      broadcast probing even when zero peers match `to_filter`).
///   2. For every target `to` in `recipients`, at least one grant with `broadcast: true` must
///      match both `from` and `to`.
///
/// If broadcast capability is missing or any matched recipient is uncovered, the entire fan-out
/// fails atomically without disclosing unauthorized target session IDs.
pub fn evaluate_broadcast_send(
    policy: &PolicyConfig,
    roles: &RoleBindings,
    from: &SessionId,
    recipients: &[SessionId],
) -> Result<(), DomainError> {
    if !policy.is_enforced() {
        return Ok(());
    }

    let sender_has_broadcast_grant = policy
        .grants
        .iter()
        .any(|grant| grant.broadcast && any_selector_matches(&grant.from, from, Some(roles)));
    if !sender_has_broadcast_grant {
        return Err(DomainError::PolicyDenied {
            from_session: from.clone(),
            reason:
                "broadcast (`to_filter`) denied by messaging policy (no `broadcast: true` grant matches sender)"
                    .to_owned(),
        });
    }

    let all_recipients_granted = recipients.iter().all(|recipient| {
        policy.grants.iter().any(|grant| {
            grant.broadcast && grant_matches_pair(grant, from, recipient, Some(roles), Some(roles))
        })
    });
    if !all_recipients_granted {
        return Err(DomainError::PolicyDenied {
            from_session: from.clone(),
            reason: "broadcast (`to_filter`) denied by messaging policy (one or more matched recipients are not covered by a `broadcast: true` grant; zero messages enqueued)".to_owned(),
        });
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn sid(raw: &str) -> SessionId {
        SessionId::parse(raw).unwrap()
    }

    fn grant(from: &[&str], to: &[&str], broadcast: bool) -> PolicyGrant {
        PolicyGrant {
            from: from.iter().map(|s| (*s).to_owned()).collect(),
            to: to.iter().map(|s| (*s).to_owned()).collect(),
            broadcast,
        }
    }

    fn role_bindings(entries: &[(&str, &[&str])]) -> RoleBindings {
        entries
            .iter()
            .map(|(id, roles)| {
                (
                    sid(id),
                    roles
                        .iter()
                        .map(|r| (*r).to_owned())
                        .collect::<BTreeSet<_>>(),
                )
            })
            .collect()
    }

    #[test]
    fn zero_config_open_mode_allows_all_direct_and_broadcast_sends() {
        let policy = PolicyConfig::default();
        assert!(!policy.enforce);
        assert!(policy.grants.is_empty());
        assert!(!policy.is_enforced());

        let roles = RoleBindings::new();
        let hank = sid("hank");
        let agnes = sid("agnes");
        let codex = sid("codex-worker-1");

        assert!(evaluate_direct_send(&policy, &roles, &hank, &agnes).is_ok());
        assert!(evaluate_broadcast_send(&policy, &roles, &hank, &[agnes, codex]).is_ok());
        assert!(evaluate_broadcast_send(&policy, &roles, &hank, &[]).is_ok());
    }

    #[test]
    fn explicit_enforce_true_with_empty_grants_locks_down_all_sends() {
        let policy = PolicyConfig {
            enforce: true,
            grants: Vec::new(),
        };
        assert!(policy.is_enforced());

        let roles = RoleBindings::new();
        let hank = sid("hank");
        let vault = sid("vault-admin-99");

        let direct_err = evaluate_direct_send(&policy, &roles, &hank, &vault).unwrap_err();
        let direct_msg = direct_err.to_string();
        assert!(matches!(
            direct_err,
            DomainError::PolicyDenied { ref from_session, .. } if from_session == &hank
        ));
        assert!(direct_msg.contains("hank"));
        assert!(direct_msg.contains("no matching grant"));
        assert!(!direct_msg.contains("vault-admin-99"));

        let bcast_err =
            evaluate_broadcast_send(&policy, &roles, &hank, std::slice::from_ref(&vault))
                .unwrap_err();
        assert!(bcast_err.to_string().contains("hank"));
        assert!(!bcast_err.to_string().contains("vault-admin-99"));

        // Even 0-target broadcast probing fails when locked down.
        assert!(evaluate_broadcast_send(&policy, &roles, &hank, &[]).is_err());
    }

    #[test]
    fn role_to_role_role_to_glob_and_session_to_role_grants_work_and_stay_default_deny() {
        let roles = role_bindings(&[
            ("hank", &["coordinator"]),
            ("agnes", &["worker", "reviewer"]),
            ("codex-1", &["worker"]),
            ("vault", &["secrets"]),
        ]);
        let policy = PolicyConfig {
            enforce: false,
            grants: vec![
                grant(&["role:coordinator"], &["role:worker"], true),
                grant(&["role:worker"], &["role:coordinator"], false),
                grant(&["role:coordinator"], &["ephemeral-?"], false),
                grant(&["audit-bot"], &["role:reviewer"], false),
            ],
        };
        assert!(policy.is_enforced());

        let hank = sid("hank");
        let agnes = sid("agnes");
        let codex_1 = sid("codex-1");
        let vault = sid("vault");
        let ephemeral_1 = sid("ephemeral-1");
        let ephemeral_12 = sid("ephemeral-12");
        let audit_bot = sid("audit-bot");
        let adhoc = sid("adhoc-session");

        // Role -> role (both broadcast: true and broadcast: false authorize direct sends).
        assert!(evaluate_direct_send(&policy, &roles, &hank, &agnes).is_ok());
        assert!(evaluate_direct_send(&policy, &roles, &hank, &codex_1).is_ok());
        assert!(evaluate_direct_send(&policy, &roles, &agnes, &hank).is_ok());

        // Role -> glob (`?` matches single char only).
        assert!(evaluate_direct_send(&policy, &roles, &hank, &ephemeral_1).is_ok());
        assert!(evaluate_direct_send(&policy, &roles, &hank, &ephemeral_12).is_err());

        // Session -> role.
        assert!(evaluate_direct_send(&policy, &roles, &audit_bot, &agnes).is_ok());
        assert!(evaluate_direct_send(&policy, &roles, &audit_bot, &codex_1).is_err());

        // Default-deny for any ungranted pair (including worker -> worker, coordinator -> vault, adhoc).
        assert!(evaluate_direct_send(&policy, &roles, &agnes, &codex_1).is_err());
        let vault_err = evaluate_direct_send(&policy, &roles, &hank, &vault).unwrap_err();
        assert!(!vault_err.to_string().contains("vault"));
        assert!(evaluate_direct_send(&policy, &roles, &adhoc, &hank).is_err());

        // Dynamic session literally named `role:coordinator` does NOT match `role:coordinator` selector.
        let spoofed_name = sid("role:coordinator");
        assert!(evaluate_direct_send(&policy, &roles, &spoofed_name, &agnes).is_err());
    }

    #[test]
    fn grants_evaluation_is_strictly_order_independent() {
        let roles = role_bindings(&[
            ("hank", &["lead"]),
            ("agnes", &["worker"]),
            ("ops-1", &["ops"]),
            ("vault", &["secrets"]),
        ]);
        let forward_grants = vec![
            grant(&["role:lead"], &["role:worker"], true),
            grant(&["role:lead"], &["role:ops"], true),
            grant(&["role:worker"], &["role:lead"], false),
            grant(&["ops-*"], &["hank"], false),
        ];
        let mut reversed_grants = forward_grants.clone();
        reversed_grants.reverse();

        let forward = PolicyConfig {
            enforce: true,
            grants: forward_grants,
        };
        let reversed = PolicyConfig {
            enforce: true,
            grants: reversed_grants,
        };

        let peers = [sid("hank"), sid("agnes"), sid("ops-1"), sid("vault")];
        for from in &peers {
            for to in &peers {
                assert_eq!(
                    evaluate_direct_send(&forward, &roles, from, to).is_ok(),
                    evaluate_direct_send(&reversed, &roles, from, to).is_ok(),
                    "direct send decision must be order-independent for {from} -> {to}"
                );
            }
            for subset in [
                vec![],
                vec![sid("agnes")],
                vec![sid("agnes"), sid("ops-1")],
                vec![sid("agnes"), sid("vault")],
            ] {
                assert_eq!(
                    evaluate_broadcast_send(&forward, &roles, from, &subset).is_ok(),
                    evaluate_broadcast_send(&reversed, &roles, from, &subset).is_ok(),
                    "broadcast decision must be order-independent for {from} -> {subset:?}"
                );
            }
        }
    }

    #[test]
    fn broadcast_requires_broadcast_true_grant_covering_every_matched_recipient_atomically() {
        let roles = role_bindings(&[
            ("hank", &["coordinator"]),
            ("agnes", &["worker"]),
            ("codex", &["worker"]),
            ("ops-1", &["ops"]),
            ("vault", &["secrets"]),
        ]);
        let policy = PolicyConfig {
            enforce: false,
            grants: vec![
                // Coordinator can broadcast to workers and ops across two separate additive grants.
                grant(&["role:coordinator"], &["role:worker"], true),
                grant(&["role:coordinator"], &["ops-*"], true),
                // Coordinator can direct-send to `vault`, but NOT broadcast (`broadcast: false`).
                grant(&["role:coordinator"], &["role:secrets"], false),
                // Workers can direct-send to coordinator, never broadcast.
                grant(&["role:worker"], &["role:coordinator"], false),
            ],
        };

        let hank = sid("hank");
        let agnes = sid("agnes");
        let codex = sid("codex");
        let ops_1 = sid("ops-1");
        let vault = sid("vault");

        // Additive across multiple `broadcast: true` grants: [agnes, codex, ops-1] succeeds!
        assert!(
            evaluate_broadcast_send(
                &policy,
                &roles,
                &hank,
                &[agnes.clone(), codex.clone(), ops_1.clone()]
            )
            .is_ok()
        );
        // Empty recipient list succeeds for a sender who has a `broadcast: true` grant.
        assert!(evaluate_broadcast_send(&policy, &roles, &hank, &[]).is_ok());

        // Direct send to `vault` succeeds (covered by broadcast: false grant),
        // but broadcast including `vault` fails atomically without disclosing `vault` or allowed peers!
        assert!(evaluate_direct_send(&policy, &roles, &hank, &vault).is_ok());
        let mixed_err =
            evaluate_broadcast_send(&policy, &roles, &hank, &[agnes.clone(), vault, codex])
                .unwrap_err();
        let mixed_msg = mixed_err.to_string();
        assert!(mixed_msg.contains("hank"));
        assert!(mixed_msg.contains("zero messages enqueued"));
        assert!(!mixed_msg.contains("vault"));
        assert!(!mixed_msg.contains("agnes"));
        assert!(!mixed_msg.contains("codex"));

        // Sender with only `broadcast: false` grants fails broadcast even to granted direct peer
        // AND fails on 0 matched targets (preventing unauthorized broadcast probing).
        let worker_err =
            evaluate_broadcast_send(&policy, &roles, &agnes, std::slice::from_ref(&hank))
                .unwrap_err();
        assert!(worker_err.to_string().contains("agnes"));
        assert!(worker_err.to_string().contains("broadcast: true"));
        assert!(!worker_err.to_string().contains("hank"));
        assert!(evaluate_broadcast_send(&policy, &roles, &agnes, &[]).is_err());
    }

    #[test]
    fn role_and_selector_validators_accept_valid_and_reject_malformed_inputs() {
        for valid_role in ["coordinator", "worker", "team-ops_1", "v2.lead"] {
            assert!(
                validate_role_name(valid_role).is_ok(),
                "expected valid role: {valid_role:?}"
            );
            assert!(
                validate_policy_selector(&format!("role:{valid_role}")).is_ok(),
                "expected valid role selector: role:{valid_role}"
            );
        }

        for invalid_role in [
            "",
            " ",
            "role:worker",
            "my role",
            "worker-*",
            "worker-?",
            "bad\trole",
        ] {
            assert!(
                validate_role_name(invalid_role).is_err(),
                "expected invalid role: {invalid_role:?}"
            );
        }

        for valid_selector in [
            "*",
            "hank",
            "worker-*",
            "bot-?",
            "role:coordinator",
            "hank@laptop-1",
            "*@laptop-1",
            "worker-*@laptop-?",
        ] {
            assert!(
                validate_policy_selector(valid_selector).is_ok(),
                "expected valid selector: {valid_selector:?}"
            );
        }

        for invalid_selector in [
            "",
            "   ",
            "role:",
            "role: ",
            "role:role:ops",
            "role:worker-*",
            "role:worker-?",
            " role:coordinator",
            "role:coordinator ",
        ] {
            assert!(
                validate_policy_selector(invalid_selector).is_err(),
                "expected invalid selector: {invalid_selector:?}"
            );
        }
    }

    #[test]
    fn federated_destination_policy_matches_qualified_and_node_glob_senders_without_role_inheritance()
     {
        let laptop1 = NodeId::parse("laptop-1").unwrap();
        let laptop2 = NodeId::parse("laptop-2").unwrap();
        let rogue = NodeId::parse("rogue-9").unwrap();

        // Even if local bindings assign `role:coordinator` to bare `hank` AND hypothetically
        // to a literal `hank@laptop-1` key, remote senders must NEVER match `role:<name>`.
        let roles = role_bindings(&[
            ("hank", &["coordinator"]),
            ("hank@laptop-1", &["coordinator"]),
            ("agnes", &["worker", "reviewer"]),
            ("codex-1", &["worker"]),
            ("vault-admin-99", &["secrets"]),
        ]);

        let policy = PolicyConfig {
            enforce: false,
            grants: vec![
                // Local role-only grant must NEVER authorize a remote sender.
                grant(&["role:coordinator"], &["role:secrets"], false),
                // Bare local session name must NOT authorize same-named remote sender.
                grant(&["hank"], &["role:secrets"], false),
                // Exact remote sender -> local role.
                grant(&["hank@laptop-1"], &["role:worker"], false),
                // Node glob -> specific local glob.
                grant(&["*@laptop-2"], &["codex-*"], false),
            ],
        };

        let hank = sid("hank");
        let bob = sid("bob");
        let agnes = sid("agnes");
        let codex_1 = sid("codex-1");
        let vault = sid("vault-admin-99");

        // Exact remote sender `hank@laptop-1` -> local `role:worker` (`agnes`, `codex-1`).
        assert!(evaluate_federated_direct_send(&policy, &roles, &hank, &laptop1, &agnes).is_ok());
        assert!(evaluate_federated_direct_send(&policy, &roles, &hank, &laptop1, &codex_1).is_ok());

        // Node glob `*@laptop-2` -> local `codex-*` succeeds, but non-matching `agnes` fails.
        assert!(evaluate_federated_direct_send(&policy, &roles, &bob, &laptop2, &codex_1).is_ok());
        assert!(evaluate_federated_direct_send(&policy, &roles, &bob, &laptop2, &agnes).is_err());

        // Remote sender NEVER inherits local `role:coordinator` or bare `hank` grants.
        let err =
            evaluate_federated_direct_send(&policy, &roles, &hank, &laptop1, &vault).unwrap_err();
        assert!(matches!(
            err,
            DomainError::PolicyDenied { ref from_session, .. }
                if from_session.as_str() == "hank@laptop-1"
        ));
        let msg = err.to_string();
        assert!(msg.contains("hank@laptop-1"));
        assert!(!msg.contains("vault-admin-99"));

        // Unknown/ungranted node is denied by default without disclosing local target.
        let rogue_err =
            evaluate_federated_direct_send(&policy, &roles, &hank, &rogue, &agnes).unwrap_err();
        assert!(rogue_err.to_string().contains("hank@rogue-9"));
        assert!(!rogue_err.to_string().contains("agnes"));

        // Order-independence holds across reversed grant lists.
        let mut reversed_grants = policy.grants.clone();
        reversed_grants.reverse();
        let reversed = PolicyConfig {
            enforce: policy.enforce,
            grants: reversed_grants,
        };
        for from in [&hank, &bob] {
            for node in [&laptop1, &laptop2, &rogue] {
                for to in [&agnes, &codex_1, &vault] {
                    assert_eq!(
                        evaluate_federated_direct_send(&policy, &roles, from, node, to).is_ok(),
                        evaluate_federated_direct_send(&reversed, &roles, from, node, to).is_ok(),
                        "federated direct send policy must be order-independent for {from}@{node} -> {to}"
                    );
                }
            }
        }

        // Zero-config open mode allows federated direct sends; enforce=true with empty grants denies.
        assert!(
            evaluate_federated_direct_send(&PolicyConfig::default(), &roles, &hank, &rogue, &vault)
                .is_ok()
        );
        let lockdown = PolicyConfig {
            enforce: true,
            grants: Vec::new(),
        };
        assert!(matches!(
            evaluate_federated_direct_send(&lockdown, &roles, &hank, &laptop1, &agnes),
            Err(DomainError::PolicyDenied { .. })
        ));

        // Bare sender containing '@' or oversized qualified ID fails with InvalidSessionId.
        let prequalified = sid("hank@laptop-1");
        assert!(matches!(
            evaluate_federated_direct_send(
                &PolicyConfig::default(),
                &roles,
                &prequalified,
                &laptop1,
                &agnes
            ),
            Err(DomainError::InvalidSessionId { .. })
        ));
        let long_session = sid(&"a".repeat(SessionId::MAX_LEN));
        assert!(matches!(
            evaluate_federated_direct_send(
                &PolicyConfig::default(),
                &roles,
                &long_session,
                &laptop1,
                &agnes
            ),
            Err(DomainError::InvalidSessionId { .. })
        ));
    }

    #[test]
    fn outbound_federated_policy_matches_local_sender_roles_and_blocks_remote_target_role_match() {
        let laptop2 = NodeId::parse("laptop-2").unwrap();
        let roles = role_bindings(&[
            ("hank", &["coordinator"]),
            ("agnes", &["worker"]),
            ("agnes@laptop-2", &["worker"]),
        ]);
        let policy = PolicyConfig {
            enforce: false,
            grants: vec![
                // Local role target must NOT match remote `agnes@laptop-2`.
                grant(&["role:coordinator"], &["role:worker"], false),
                // Explicit remote node glob DOES authorize local `role:coordinator` -> `*@laptop-2`.
                grant(&["role:coordinator"], &["ops-*@laptop-2"], false),
            ],
        };

        let hank = sid("hank");
        let agnes = sid("agnes");
        let ops_1 = sid("ops-1");

        assert!(evaluate_outbound_federated_send(&policy, &roles, &hank, &ops_1, &laptop2).is_ok());
        let err =
            evaluate_outbound_federated_send(&policy, &roles, &hank, &agnes, &laptop2).unwrap_err();
        assert!(matches!(
            err,
            DomainError::PolicyDenied { ref from_session, .. } if from_session == &hank
        ));
        assert!(!err.to_string().contains("agnes"));
        assert!(!err.to_string().contains("laptop-2"));
    }
}
