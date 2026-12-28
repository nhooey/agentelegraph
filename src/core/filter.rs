//! Pure `*`/`?` glob matching, unified send targeting, and atomic recipient count guards.

use wildmatch::WildMatch;

use crate::core::model::{DomainError, IdempotencyKey, NodeId, PeerAddress, SessionId};
pub use crate::core::query::SessionSelector;

/// Backwards-compatible alias for [`SessionSelector`] used by existing callers.
pub type SessionFilter = SessionSelector;

/// Matches `text` against a case-sensitive glob `pattern` via [`wildmatch::WildMatch`].
///
/// Supports `*` (matches zero or more Unicode scalar values) and `?` (matches any single
/// Unicode scalar value). All other characters match literally.
#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    WildMatch::new(pattern).matches(text)
}

/// Validated recipient target for `send_message`, making mutually exclusive 1:1 local,
/// host-qualified remote, and local-only filtered sends plus required count guards
/// unrepresentable when invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendTarget {
    Single(SessionId),
    Remote {
        session: SessionId,
        node: NodeId,
    },
    Filtered {
        filter: Box<SessionSelector>,
        min_recipients: usize,
        max_recipients: usize,
        dry_run: bool,
    },
}

/// Validates the mutually exclusive `to_session` / `to_filter` inputs and count guard bounds
/// in single-host mode (`local_node: None`).
pub fn resolve_send_target(
    to_session: Option<&str>,
    to_filter: Option<SessionSelector>,
    min_recipients: Option<usize>,
    max_recipients: Option<usize>,
    dry_run: bool,
) -> Result<SendTarget, DomainError> {
    resolve_send_target_for_node(
        to_session,
        to_filter,
        min_recipients,
        max_recipients,
        dry_run,
        None,
    )
}

/// Validates the mutually exclusive `to_session` / `to_filter` inputs, host-scoped peer
/// addressing when `local_node` is configured, local-only `to_filter` constraints, and count
/// guard bounds.
///
/// - When `local_node` is `Some(local)`: parses `to_session` via [`PeerAddress::parse`] and
///   normalizes `session@<local>` to [`SendTarget::Single`], routing other `session@<remote>`
///   targets to [`SendTarget::Remote`].
/// - When `local_node` is `None` (single-host mode): keeps flat [`SessionId::parse`] parsing
///   so legacy single-host sessions remain backward-compatible.
/// - Rejects `'@'` node qualifiers in `to_filter.session_id` with
///   [`DomainError::CrossNodeFilterUnsupported`] because `to_filter` is strictly local-only in
///   MVP.
pub fn resolve_send_target_for_node(
    to_session: Option<&str>,
    to_filter: Option<SessionSelector>,
    min_recipients: Option<usize>,
    max_recipients: Option<usize>,
    dry_run: bool,
    local_node: Option<&NodeId>,
) -> Result<SendTarget, DomainError> {
    match (to_session, to_filter) {
        (Some(_), Some(_)) => Err(DomainError::AmbiguousRecipientTarget),
        (None, None) => Err(DomainError::MissingRecipientTarget),
        (Some(raw), None) => match local_node {
            Some(local) => match PeerAddress::parse(raw)?.normalize_for_local_node(Some(local)) {
                PeerAddress::Local(session) => Ok(SendTarget::Single(session)),
                PeerAddress::Remote { session, node } => Ok(SendTarget::Remote { session, node }),
            },
            None => Ok(SendTarget::Single(SessionId::parse(raw)?)),
        },
        (None, Some(filter)) => {
            if let Some(pattern) = filter
                .session_id
                .as_deref()
                .filter(|pattern| pattern.contains('@'))
            {
                return Err(DomainError::CrossNodeFilterUnsupported {
                    pattern: pattern.to_owned(),
                });
            }
            let max = max_recipients.ok_or(DomainError::MissingMaxRecipients)?;
            let min = min_recipients.unwrap_or(1);
            if min > max {
                return Err(DomainError::InvalidRecipientBounds {
                    min_recipients: min,
                    max_recipients: max,
                });
            }
            Ok(SendTarget::Filtered {
                filter: Box::new(filter),
                min_recipients: min,
                max_recipients: max,
                dry_run,
            })
        }
    }
}

/// Validates `wait_reply_seconds` against the resolved send target and `dry_run` flag.
///
/// Returns `Ok(Some(secs))` when a bounded synchronous reply wait (`> 0`) is requested for a
/// live single-recipient send, `Ok(None)` for fire-and-forget (`None` or `Some(0)`), or
/// `Err(DomainError::WaitReplyUnsupported { .. })` when combined with `dry_run` or `to_filter`.
pub fn validate_wait_reply_seconds(
    wait_reply_seconds: Option<u64>,
    target: &SendTarget,
    dry_run: bool,
) -> Result<Option<u64>, DomainError> {
    let Some(secs) = wait_reply_seconds.filter(|&s| s > 0) else {
        return Ok(None);
    };
    if dry_run {
        return Err(DomainError::WaitReplyUnsupported {
            reason: "`wait_reply_seconds` cannot be combined with `dry_run: true`",
        });
    }
    if matches!(target, SendTarget::Filtered { .. }) {
        return Err(DomainError::WaitReplyUnsupported {
            reason: "`wait_reply_seconds` is only supported for single-recipient `to_session` sends, not `to_filter`",
        });
    }
    Ok(Some(secs))
}

/// Validates an optional `idempotency_key` against the resolved send target.
///
/// Returns `Ok(Some(key))` for a valid key on a single-recipient send, `Ok(None)` when no key
/// was supplied, or a typed [`DomainError`] when combined with `to_filter` or invalid.
pub fn validate_idempotency_key(
    idempotency_key: Option<&str>,
    target: &SendTarget,
) -> Result<Option<IdempotencyKey>, DomainError> {
    let Some(raw) = idempotency_key else {
        return Ok(None);
    };
    if matches!(target, SendTarget::Filtered { .. }) {
        return Err(DomainError::IdempotencyKeyUnsupported {
            reason: "`idempotency_key` is only supported for single-recipient `to_session` sends, not `to_filter`",
        });
    }
    Ok(Some(IdempotencyKey::parse(raw)?))
}

/// Enforces `min_recipients <= matched.len() <= max_recipients` before any messages are enqueued.
pub fn check_recipient_count_guard(
    matched: &[SessionId],
    min_recipients: usize,
    max_recipients: usize,
) -> Result<(), DomainError> {
    let matched_count = matched.len();
    if matched_count < min_recipients || matched_count > max_recipients {
        return Err(DomainError::RecipientCountGuardFailed {
            matched_count,
            min_recipients,
            max_recipients,
            matched_sessions: matched.iter().map(|id| id.as_str().to_owned()).collect(),
        });
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::core::harness::Harness;
    use crate::core::model::{
        ClientVendor, PeerSummary, RecipientStatus, RegisterMode, TimestampMs,
    };

    fn peer(id: &str, vendor: Harness, workspace: &str, mode: RegisterMode) -> PeerSummary {
        PeerSummary {
            session_id: SessionId::parse(id).unwrap(),
            vendor: ClientVendor::Known(vendor),
            workspace: workspace.to_owned(),
            description: None,
            conversation_id: None,
            metadata: std::collections::BTreeMap::new(),
            supports_claude_channel: vendor == Harness::ClaudeCode,
            mode,
            registered_at: TimestampMs::new(1_000).unwrap(),
            last_seen_at: TimestampMs::new(2_000).unwrap(),
            unread_count: 0,
        }
    }

    #[test]
    fn glob_match_handles_exact_wildcards_unicode_and_edge_cases() {
        assert!(glob_match("", ""));
        assert!(!glob_match("", "a"));
        assert!(glob_match("*", ""));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("***", "anything"));
        assert!(!glob_match("?", ""));
        assert!(glob_match("?", "a"));
        assert!(glob_match("?", "é"));
        assert!(glob_match("?", "🚀"));
        assert!(!glob_match("?", "ab"));

        // Non-glob syntax characters match literally (not character classes, braces, or escapes)
        assert!(glob_match("repo-[1]", "repo-[1]"));
        assert!(!glob_match("repo-[1]", "repo-1"));
        assert!(glob_match("{a,b}", "{a,b}"));
        assert!(!glob_match("{a,b}", "a"));
        assert!(glob_match(r"a\b", r"a\b"));
        assert!(!glob_match(r"a\*b", "a*b"));

        // Exact & case-sensitive
        assert!(glob_match("worker-1", "worker-1"));
        assert!(!glob_match("Worker-1", "worker-1"));

        // Prefix / suffix / infix wildcards
        assert!(glob_match("worker-*", "worker-1"));
        assert!(glob_match("worker-*", "worker-"));
        assert!(!glob_match("worker-*", "boss-1"));
        assert!(glob_match("*/agentelegraph", "/repos/dev/agentelegraph"));
        assert!(!glob_match("*/agentelegraph", "/repos/dev/other"));
        assert!(glob_match("a*b*c", "axxxbyyyc"));
        assert!(glob_match("a*b*c", "abc"));
        assert!(!glob_match("a*b*c", "ab"));
        assert!(glob_match("worker-?", "worker-1"));
        assert!(!glob_match("worker-?", "worker-12"));

        // Repeated star backtracking stress check (linear/fast, no exponential blowup)
        let long = "a".repeat(64);
        assert!(!glob_match("*a*a*a*a*a*a*b", &long));
    }

    #[test]
    fn session_filter_ands_facets_and_ors_arrays() {
        let p_claude = peer(
            "claude-worker-1",
            Harness::ClaudeCode,
            "/repo/agentelegraph",
            RegisterMode::Listen,
        );
        let p_codex = peer(
            "codex-worker-2",
            Harness::Codex,
            "/repo/agentelegraph",
            RegisterMode::OnDemand,
        );
        let p_agy = peer(
            "agy-main",
            Harness::Antigravity,
            "/repo/other",
            RegisterMode::SendOnly,
        );

        let filter = SessionFilter {
            session_id: Some("*-worker-?".to_owned()),
            conversation_id: None,
            vendor: vec![
                ClientVendor::Known(Harness::ClaudeCode),
                ClientVendor::Known(Harness::Codex),
            ],
            workspace: Some("*/agentelegraph".to_owned()),
            mode: vec![RegisterMode::Listen, RegisterMode::OnDemand],
            status: vec![RecipientStatus::Listening, RecipientStatus::Idle],
            exclude_self: None,
            exclude_sessions: vec!["codex-worker-2".to_owned()],
            ttl_seconds: None,
            last_seen_within_seconds: None,
        };

        assert!(filter.matches(&p_claude, RecipientStatus::Listening, None, false));
        // Excluded explicitly by exclude_sessions
        assert!(!filter.matches(&p_codex, RecipientStatus::Idle, None, false));
        // Fails status facet
        assert!(!filter.matches(&p_claude, RecipientStatus::Stale, None, false));
        // Fails workspace, vendor, mode, and session_id
        assert!(!filter.matches(&p_agy, RecipientStatus::Listening, None, false));
    }

    #[test]
    fn session_filter_exclude_self_respects_call_site_defaults_and_override() {
        let caller = SessionId::parse("me").unwrap();
        let me = peer("me", Harness::Antigravity, "/repo", RegisterMode::Listen);
        let other = peer("other", Harness::Codex, "/repo", RegisterMode::Listen);

        let default_filter = SessionFilter::default();
        // list_sessions default: false (includes self)
        assert!(default_filter.matches(&me, RecipientStatus::Listening, Some(&caller), false));
        // send_message default: true (excludes self)
        assert!(!default_filter.matches(&me, RecipientStatus::Listening, Some(&caller), true));
        assert!(default_filter.matches(&other, RecipientStatus::Listening, Some(&caller), true));

        // Explicit override exclude_self: Some(false) allows self-match even on send_message
        let include_self = SessionFilter {
            exclude_self: Some(false),
            ..SessionFilter::default()
        };
        assert!(include_self.matches(&me, RecipientStatus::Listening, Some(&caller), true));

        // Explicit override exclude_self: Some(true) excludes self on list_sessions
        let exclude_self = SessionFilter {
            exclude_self: Some(true),
            ..SessionFilter::default()
        };
        assert!(!exclude_self.matches(&me, RecipientStatus::Listening, Some(&caller), false));
    }

    #[test]
    fn resolve_send_target_enforces_mutual_exclusion_and_count_bounds() {
        assert_eq!(
            resolve_send_target(None, None, None, None, false),
            Err(DomainError::MissingRecipientTarget)
        );
        assert_eq!(
            resolve_send_target(
                Some("peer"),
                Some(SessionSelector::default()),
                None,
                Some(2),
                false
            ),
            Err(DomainError::AmbiguousRecipientTarget)
        );
        assert_eq!(
            resolve_send_target(None, Some(SessionSelector::default()), None, None, false),
            Err(DomainError::MissingMaxRecipients)
        );
        assert_eq!(
            resolve_send_target(
                None,
                Some(SessionSelector::default()),
                Some(3),
                Some(2),
                false
            ),
            Err(DomainError::InvalidRecipientBounds {
                min_recipients: 3,
                max_recipients: 2,
            })
        );

        let filtered =
            resolve_send_target(None, Some(SessionSelector::default()), None, Some(5), true)
                .unwrap();
        assert_eq!(
            filtered,
            SendTarget::Filtered {
                filter: Box::new(SessionSelector::default()),
                min_recipients: 1,
                max_recipients: 5,
                dry_run: true,
            }
        );

        let zero_min = resolve_send_target(
            None,
            Some(SessionSelector::default()),
            Some(0),
            Some(5),
            false,
        )
        .unwrap();
        assert_eq!(
            zero_min,
            SendTarget::Filtered {
                filter: Box::new(SessionSelector::default()),
                min_recipients: 0,
                max_recipients: 5,
                dry_run: false,
            }
        );
    }

    #[test]
    fn check_recipient_count_guard_enforces_min_and_max_with_matched_ids() {
        let a = SessionId::parse("a").unwrap();
        let b = SessionId::parse("b").unwrap();
        let c = SessionId::parse("c").unwrap();

        assert!(check_recipient_count_guard(&[a.clone(), b.clone()], 1, 2).is_ok());
        assert!(check_recipient_count_guard(&[], 0, 2).is_ok());

        let too_few = check_recipient_count_guard(&[], 1, 2).unwrap_err();
        assert_eq!(
            too_few,
            DomainError::RecipientCountGuardFailed {
                matched_count: 0,
                min_recipients: 1,
                max_recipients: 2,
                matched_sessions: Vec::new(),
            }
        );
        assert!(too_few.to_string().contains("below `min_recipients` (1)"));

        let too_many = check_recipient_count_guard(&[a, b, c], 1, 2).unwrap_err();
        assert_eq!(
            too_many,
            DomainError::RecipientCountGuardFailed {
                matched_count: 3,
                min_recipients: 1,
                max_recipients: 2,
                matched_sessions: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
            }
        );
        let msg = too_many.to_string();
        assert!(msg.contains("matched 3 sessions"));
        assert!(msg.contains("\"a\", \"b\", \"c\""));
        assert!(msg.contains("exceeds `max_recipients` (2)"));
    }

    #[test]
    fn validate_wait_reply_seconds_rejects_filter_and_dry_run_and_allows_zero_or_single() {
        let single = SendTarget::Single(SessionId::parse("peer").unwrap());
        let filtered = SendTarget::Filtered {
            filter: Box::new(SessionSelector::default()),
            min_recipients: 1,
            max_recipients: 2,
            dry_run: false,
        };

        assert_eq!(validate_wait_reply_seconds(None, &single, false), Ok(None));
        assert_eq!(
            validate_wait_reply_seconds(Some(0), &single, false),
            Ok(None)
        );
        assert_eq!(
            validate_wait_reply_seconds(Some(0), &filtered, true),
            Ok(None)
        );
        assert_eq!(
            validate_wait_reply_seconds(Some(15), &single, false),
            Ok(Some(15))
        );
        assert!(matches!(
            validate_wait_reply_seconds(Some(15), &single, true),
            Err(DomainError::WaitReplyUnsupported { .. })
        ));
        assert!(matches!(
            validate_wait_reply_seconds(Some(15), &filtered, false),
            Err(DomainError::WaitReplyUnsupported { .. })
        ));
    }

    #[test]
    fn validate_idempotency_key_accepts_single_and_rejects_filter_or_invalid_keys() {
        let single = SendTarget::Single(SessionId::parse("peer").unwrap());
        let filtered = SendTarget::Filtered {
            filter: Box::new(SessionSelector::default()),
            min_recipients: 1,
            max_recipients: 2,
            dry_run: false,
        };

        assert_eq!(validate_idempotency_key(None, &single), Ok(None));
        assert_eq!(validate_idempotency_key(None, &filtered), Ok(None));
        assert_eq!(
            validate_idempotency_key(Some("  req-123  "), &single)
                .unwrap()
                .map(|k| k.as_str().to_owned()),
            Some("req-123".to_owned())
        );
        assert!(matches!(
            validate_idempotency_key(Some("req-123"), &filtered),
            Err(DomainError::IdempotencyKeyUnsupported { .. })
        ));
        assert!(matches!(
            validate_idempotency_key(Some("   "), &single),
            Err(DomainError::InvalidIdempotencyKey { .. })
        ));

        let remote = SendTarget::Remote {
            session: SessionId::parse("agnes").unwrap(),
            node: NodeId::parse("laptop-2").unwrap(),
        };
        assert_eq!(
            validate_idempotency_key(Some("  rem-key-1  "), &remote)
                .unwrap()
                .map(|k| k.as_str().to_owned()),
            Some("rem-key-1".to_owned())
        );
        assert_eq!(
            validate_wait_reply_seconds(Some(30), &remote, false),
            Ok(Some(30))
        );
        assert!(matches!(
            validate_wait_reply_seconds(Some(30), &remote, true),
            Err(DomainError::WaitReplyUnsupported { .. })
        ));
    }

    #[test]
    fn resolve_send_target_for_node_routes_local_self_node_remote_and_rejects_cross_node_filter() {
        let local_node = NodeId::parse("laptop-1").unwrap();
        let remote_node = NodeId::parse("laptop-2").unwrap();

        // Bare local session routes locally.
        assert_eq!(
            resolve_send_target_for_node(Some("agnes"), None, None, None, false, Some(&local_node),),
            Ok(SendTarget::Single(SessionId::parse("agnes").unwrap()))
        );

        // Self-node qualified session normalizes to local Single.
        assert_eq!(
            resolve_send_target_for_node(
                Some("  agnes@laptop-1  "),
                None,
                None,
                None,
                false,
                Some(&local_node),
            ),
            Ok(SendTarget::Single(SessionId::parse("agnes").unwrap()))
        );

        // Remote peer address resolves to SendTarget::Remote.
        assert_eq!(
            resolve_send_target_for_node(
                Some("agnes@laptop-2"),
                None,
                None,
                None,
                false,
                Some(&local_node),
            ),
            Ok(SendTarget::Remote {
                session: SessionId::parse("agnes").unwrap(),
                node: remote_node,
            })
        );

        // Malformed peer addresses and invalid node IDs fail cleanly under federation.
        assert!(matches!(
            resolve_send_target_for_node(Some("a@b@c"), None, None, None, false, Some(&local_node),),
            Err(DomainError::InvalidPeerAddress { .. })
        ));
        assert!(matches!(
            resolve_send_target_for_node(
                Some("agnes@UPPER"),
                None,
                None,
                None,
                false,
                Some(&local_node),
            ),
            Err(DomainError::InvalidNodeId { .. })
        ));

        // Single-host mode (`local_node: None`) keeps flat SessionId parsing for backward compat.
        assert_eq!(
            resolve_send_target_for_node(Some("legacy@host"), None, None, None, false, None),
            Ok(SendTarget::Single(SessionId::parse("legacy@host").unwrap()))
        );

        // `to_filter.session_id` rejects `@` node qualifiers with clear guidance in both modes.
        for node in [Some(&local_node), None] {
            let err = resolve_send_target_for_node(
                None,
                Some(SessionSelector {
                    session_id: Some("*@laptop-2".to_owned()),
                    ..SessionSelector::default()
                }),
                None,
                Some(5),
                false,
                node,
            )
            .unwrap_err();
            assert_eq!(
                err,
                DomainError::CrossNodeFilterUnsupported {
                    pattern: "*@laptop-2".to_owned(),
                }
            );
            let msg = err.to_string();
            assert!(msg.contains("local-only"));
            assert!(msg.contains("session@node"));
        }
    }
}
