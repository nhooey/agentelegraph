use tokio_util::sync::CancellationToken;

use crate::broker::{BrokerError, WaitAuthPlan};
use crate::core::{DomainError, RegisterMode, SessionId};
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};

use super::test_broker;

#[tokio::test]
async fn spoofing_another_session_is_rejected() {
    let broker = test_broker();
    let agy = broker
        .register(
            RegisterParams {
                session_id: Some("agy".to_owned()),
                vendor: "antigravity".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    let codex = broker
        .register(
            RegisterParams {
                session_id: Some("codex".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: None,
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;

    let err = broker
        .send_message(
            SendMessageParams {
                from_session: Some("codex".to_owned()),
                to_session: Some("codex".to_owned()),
                body: "forged".to_owned(),
                ..SendMessageParams::default()
            },
            Some(&agy.session.binding()),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        BrokerError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    let drain_err = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy".to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&codex.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        drain_err,
        BrokerError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    // Wrong secret while bound to another session is still rejected.
    let wrong_secret_err = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy".to_owned()),
                session_secret: Some("wrong-secret".to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&codex.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        wrong_secret_err,
        BrokerError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    // Valid target session_secret allows re-binding a bound connection (e.g., after
    // HTTP pre-registration during `/agentelegraph register as "<new-name>"`).
    let (switched, resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy".to_owned()),
                session_secret: Some(agy.session_secret.clone()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            Some(&codex.session.binding()),
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(switched.as_str(), "agy");
    assert!(resp.data.timed_out);
}

#[tokio::test]
async fn wait_for_message_recovers_missing_session_on_restart_without_weakening_auth() {
    let broker = test_broker();

    // 1. Fresh DB / missing session with stale secret + vendor/workspace re-registers cleanly.
    let (resolved, recovered) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy-recover".to_owned()),
                session_secret: Some("stale-secret-from-before-wipe".to_owned()),
                timeout_seconds: Some(0),
                vendor: Some("antigravity".to_owned()),
                workspace: Some("/repo/agentelegraph".to_owned()),
                mode: Some(RegisterMode::Listen),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resolved.as_str(), "agy-recover");
    assert!(recovered.data.timed_out);
    let fresh_secret = recovered
        .data
        .session_secret
        .expect("re-registering a missing session must return a fresh session_secret");
    assert_ne!(fresh_secret, "stale-secret-from-before-wipe");

    // 2. Existing session with a wrong secret is STILL rejected even when vendor/workspace are supplied.
    let err = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy-recover".to_owned()),
                session_secret: Some("wrong-secret".to_owned()),
                timeout_seconds: Some(0),
                vendor: Some("antigravity".to_owned()),
                workspace: Some("/repo/agentelegraph".to_owned()),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        BrokerError::Domain(DomainError::UnauthorizedSession { .. })
    ));

    // 3. Existing session with the valid secret re-binds cleanly on an unbound connection.
    let (_, rebound) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("agy-recover".to_owned()),
                session_secret: Some(fresh_secret),
                timeout_seconds: Some(0),
                vendor: Some("antigravity".to_owned()),
                workspace: Some("/repo/agentelegraph".to_owned()),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(rebound.data.timed_out);
    assert!(rebound.data.session_secret.is_none());
}

mod wait_auth_plan_proptests {
    use proptest::prelude::*;

    use super::*;

    fn opt_field_strategy() -> impl Strategy<Value = Option<String>> {
        prop_oneof![
            Just(None),
            Just(Some(String::new())),
            Just(Some("   \t ".to_owned())),
            "[a-zA-Z0-9/_-]{1,16}".prop_map(Some),
        ]
    }

    fn is_non_blank(field: &Option<String>) -> bool {
        field.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    proptest! {
        #[test]
        fn wait_auth_plan_classification_preserves_invariants(
            has_bound in any::<bool>(),
            session_id in opt_field_strategy(),
            vendor in opt_field_strategy(),
            workspace in opt_field_strategy(),
            session_secret in opt_field_strategy(),
        ) {
            let bound = has_bound.then(|| (SessionId::parse("bound-peer").unwrap(), 1));
            let params = WaitForMessageParams {
                session_id: session_id.clone(),
                vendor: vendor.clone(),
                workspace: workspace.clone(),
                session_secret: session_secret.clone(),
                ..WaitForMessageParams::default()
            };

            let plan = WaitAuthPlan::plan(bound.as_ref(), &params);
            let has_metadata =
                is_non_blank(&session_id) && is_non_blank(&vendor) && is_non_blank(&workspace);
            let has_secret = is_non_blank(&session_secret);

            if has_bound {
                prop_assert_eq!(plan, WaitAuthPlan::Bound);
            } else if !has_secret && has_metadata {
                prop_assert_eq!(plan, WaitAuthPlan::AutoRegister);
            } else {
                prop_assert_eq!(
                    plan,
                    WaitAuthPlan::AuthenticateOrRecover {
                        can_recover_missing: has_metadata,
                    }
                );
            }
        }
    }
}

#[tokio::test]
async fn wait_for_message_recovers_static_identity_after_db_reset_when_secret_matches() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use crate::broker::{BrokerOptions, BrokerService, ManualClock, ResolvedStaticIdentity};
    use crate::config::SessionsConfig;
    use crate::core::SessionSecret;
    use crate::storage::{InMemoryStore, StorageError};

    use super::shipped_display_format;

    let clock = ManualClock::from_millis(10_000).unwrap();
    let hank_id = SessionId::parse("hank").unwrap();
    let hank_secret = SessionSecret::parse("hank-static-recovery-secret").unwrap();
    let static_identities = BTreeMap::from([(
        hank_id.clone(),
        ResolvedStaticIdentity {
            secret: hank_secret.clone(),
            secret_env: None,
            allow_takeover: true,
            description: Some("Static Hank".to_owned()),
            roles: BTreeSet::new(),
            wake: None,
        },
    )]);

    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        shipped_display_format(),
    )
    .with_clock(Arc::new(clock))
    .with_timing_dir(None)
    .with_static_identities(static_identities);
    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);

    // 1. Wrong secret on missing static identity must fail closed with UnauthorizedSession.
    let bad_err = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("hank".to_owned()),
                vendor: Some("claude-code".to_owned()),
                workspace: Some("/repo".to_owned()),
                session_secret: Some("wrong-secret".to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(
        bad_err,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // 2. Matching static secret recovers cleanly after DB reset without re-calling register.
    let (recovered_id, resp) = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("hank".to_owned()),
                vendor: Some("claude-code".to_owned()),
                workspace: Some("/repo".to_owned()),
                session_secret: Some(hank_secret.as_str().to_owned()),
                mode: Some(RegisterMode::Listen),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(recovered_id, hank_id);
    assert!(resp.data.timed_out);
    assert_eq!(
        resp.data.session_secret.as_deref(),
        Some(hank_secret.as_str())
    );
    assert_eq!(broker.session_epoch(&hank_id).await.unwrap(), Some(1));
}
