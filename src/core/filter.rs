//! Pure recipient filtering and `*`/`?` glob matching backed by `wildmatch`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wildmatch::WildMatch;

use crate::core::model::{
    ClientVendor, DomainError, IdempotencyKey, PeerSummary, RecipientStatus, RegisterMode,
    SessionId,
};

/// Matches `text` against a case-sensitive glob `pattern` via [`wildmatch::WildMatch`].
///
/// Supports `*` (matches zero or more Unicode scalar values) and `?` (matches any single
/// Unicode scalar value). All other characters match literally.
#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    WildMatch::new(pattern).matches(text)
}

/// Programmatic, typed faceted filter for querying sessions in `list_sessions`
/// and selecting recipients in `send_message`.
///
/// All specified facets are AND-ed; array facets (`vendor`, `mode`, `status`) are OR-ed
/// within each facet and match all values when empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionFilter {
    /// Exact session ID or case-sensitive glob pattern (`*` matches 0+ chars, `?` matches 1 char).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Match sessions whose vendor is in this list (empty matches any vendor).
    #[serde(default)]
    pub vendor: Vec<ClientVendor>,
    /// Exact workspace or case-sensitive glob pattern (`*` / `?`, e.g. `"*/agentelegraph"`).
    #[serde(default)]
    pub workspace: Option<String>,
    /// Match sessions whose registration mode is in this list (empty matches any mode).
    #[serde(default)]
    pub mode: Vec<RegisterMode>,
    /// Match sessions whose live liveness status is in this list (`"listening"`, `"idle"`, `"stale"`; empty matches any non-expired status).
    #[serde(default)]
    pub status: Vec<RecipientStatus>,
    /// Whether to exclude the caller's own session (defaults to `false` on `list_sessions` and `true` on `send_message`).
    #[serde(default)]
    pub exclude_self: Option<bool>,
    /// Explicit session IDs to exclude from the result.
    #[serde(default)]
    pub exclude_sessions: Vec<String>,
    /// Optional override for the session liveness window in seconds.
    #[serde(default)]
    pub ttl_seconds: Option<u64>,
}

impl SessionFilter {
    /// Returns `true` when this filter explicitly asks to include `RecipientStatus::Stale` sessions.
    pub fn includes_stale(&self) -> bool {
        self.status.contains(&RecipientStatus::Stale)
    }

    /// Resolves whether the caller's own session should be excluded given the call-site default.
    pub fn effective_exclude_self(&self, default_exclude_self: bool) -> bool {
        self.exclude_self.unwrap_or(default_exclude_self)
    }

    /// Evaluates whether `peer` with live `status` matches every facet in this filter.
    pub fn matches(
        &self,
        peer: &PeerSummary,
        status: RecipientStatus,
        caller_session: Option<&SessionId>,
        default_exclude_self: bool,
    ) -> bool {
        if self.effective_exclude_self(default_exclude_self)
            && caller_session.is_some_and(|caller| *caller == peer.session_id)
        {
            return false;
        }

        if self
            .exclude_sessions
            .iter()
            .any(|excluded| excluded.trim() == peer.session_id.as_str())
        {
            return false;
        }

        if let Some(pattern) = self.session_id.as_deref()
            && !glob_match(pattern, peer.session_id.as_str())
        {
            return false;
        }

        if !self.vendor.is_empty() && !self.vendor.contains(&peer.vendor) {
            return false;
        }

        if let Some(pattern) = self.workspace.as_deref()
            && !glob_match(pattern, &peer.workspace)
        {
            return false;
        }

        if !self.mode.is_empty() && !self.mode.contains(&peer.mode) {
            return false;
        }

        if !self.status.is_empty() && !self.status.contains(&status) {
            return false;
        }

        true
    }
}

/// Validated recipient target for `send_message`, making mutually exclusive 1:1 vs filtered
/// sends and required count guards unrepresentable when invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendTarget {
    Single(SessionId),
    Filtered {
        filter: SessionFilter,
        min_recipients: usize,
        max_recipients: usize,
        dry_run: bool,
    },
}

/// Validates the mutually exclusive `to_session` / `to_filter` inputs and count guard bounds.
pub fn resolve_send_target(
    to_session: Option<&str>,
    to_filter: Option<SessionFilter>,
    min_recipients: Option<usize>,
    max_recipients: Option<usize>,
    dry_run: bool,
) -> Result<SendTarget, DomainError> {
    match (to_session, to_filter) {
        (Some(_), Some(_)) => Err(DomainError::AmbiguousRecipientTarget),
        (None, None) => Err(DomainError::MissingRecipientTarget),
        (Some(raw), None) => Ok(SendTarget::Single(SessionId::parse(raw)?)),
        (None, Some(filter)) => {
            let max = max_recipients.ok_or(DomainError::MissingMaxRecipients)?;
            let min = min_recipients.unwrap_or(1);
            if min > max {
                return Err(DomainError::InvalidRecipientBounds {
                    min_recipients: min,
                    max_recipients: max,
                });
            }
            Ok(SendTarget::Filtered {
                filter,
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
    use crate::core::model::TimestampMs;

    fn peer(id: &str, vendor: Harness, workspace: &str, mode: RegisterMode) -> PeerSummary {
        PeerSummary {
            session_id: SessionId::parse(id).unwrap(),
            vendor: ClientVendor::Known(vendor),
            workspace: workspace.to_owned(),
            description: None,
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
                Some(SessionFilter::default()),
                None,
                Some(2),
                false
            ),
            Err(DomainError::AmbiguousRecipientTarget)
        );
        assert_eq!(
            resolve_send_target(None, Some(SessionFilter::default()), None, None, false),
            Err(DomainError::MissingMaxRecipients)
        );
        assert_eq!(
            resolve_send_target(
                None,
                Some(SessionFilter::default()),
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
            resolve_send_target(None, Some(SessionFilter::default()), None, Some(5), true).unwrap();
        assert_eq!(
            filtered,
            SendTarget::Filtered {
                filter: SessionFilter::default(),
                min_recipients: 1,
                max_recipients: 5,
                dry_run: true,
            }
        );

        let zero_min = resolve_send_target(
            None,
            Some(SessionFilter::default()),
            Some(0),
            Some(5),
            false,
        )
        .unwrap();
        assert_eq!(
            zero_min,
            SendTarget::Filtered {
                filter: SessionFilter::default(),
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
            filter: SessionFilter::default(),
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
            filter: SessionFilter::default(),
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
    }
}
