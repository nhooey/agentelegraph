use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::broker::{
    BrokerError, BrokerOptions, BrokerService, ManualClock, ResolvedStaticIdentity,
    StaticIdentityResolutionError, resolve_static_identities_with,
};
use crate::channels::PushDriver;
use crate::config::{SessionsConfig, StaticIdentityConfig};
use crate::core::{ClientVendor, DomainError, Harness, RegisterMode, SessionId, SessionSecret};
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use crate::storage::{InMemoryStore, StorageError};

use super::shipped_display_format;

fn env_reader(vars: BTreeMap<String, String>) -> impl Fn(&str) -> Option<String> {
    move |key| vars.get(key).cloned()
}

fn file_reader(files: BTreeMap<PathBuf, String>) -> impl Fn(&Path) -> Result<String, io::Error> {
    move |path| {
        files
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing test secret file"))
    }
}

#[test]
fn resolves_static_identities_from_env_and_file_with_trimming_tilde_and_redaction() {
    let configured = BTreeMap::from([
        (
            "hank".to_owned(),
            StaticIdentityConfig {
                secret_env: Some("HANK_SECRET".to_owned()),
                secret_file: None,
                description: Some("  Permanent Hank  ".to_owned()),
                allow_takeover: true,
                roles: vec!["coordinator".to_owned(), "ops".to_owned()],
                wake_command: Vec::new(),
                wake_cooldown_seconds: 30,
                wake_timeout_seconds: 300,
                wake_working_dir: None,
            },
        ),
        (
            "agnes".to_owned(),
            StaticIdentityConfig {
                secret_env: None,
                secret_file: Some(PathBuf::from("~/.config/agentelegraph/agnes.secret")),
                description: Some("   ".to_owned()),
                allow_takeover: false,
                roles: Vec::new(),
                wake_command: Vec::new(),
                wake_cooldown_seconds: 30,
                wake_timeout_seconds: 300,
                wake_working_dir: None,
            },
        ),
    ]);

    let envs = BTreeMap::from([("HANK_SECRET".to_owned(), "  hank-super-secret\n".to_owned())]);
    let files = BTreeMap::from([(
        PathBuf::from("/home/tester/.config/agentelegraph/agnes.secret"),
        "agnes-file-secret\r\n".to_owned(),
    )]);

    let resolved = resolve_static_identities_with(
        &configured,
        Some(Path::new("/home/tester")),
        env_reader(envs),
        file_reader(files),
    )
    .unwrap();

    let hank = resolved.get(&SessionId::parse("hank").unwrap()).unwrap();
    assert_eq!(hank.secret.as_str(), "hank-super-secret");
    assert!(hank.allow_takeover);
    assert_eq!(hank.description.as_deref(), Some("Permanent Hank"));
    assert_eq!(
        hank.roles,
        BTreeSet::from(["coordinator".to_owned(), "ops".to_owned()])
    );

    let agnes = resolved.get(&SessionId::parse("agnes").unwrap()).unwrap();
    assert_eq!(agnes.secret.as_str(), "agnes-file-secret");
    assert!(!agnes.allow_takeover);
    assert_eq!(agnes.description, None);
    assert!(agnes.roles.is_empty());

    // Debug output must never leak secret values.
    let debug_dump = format!("{resolved:?}");
    assert!(!debug_dump.contains("hank-super-secret"));
    assert!(!debug_dump.contains("agnes-file-secret"));
}

#[test]
fn resolves_static_identity_wake_config_with_tilde_expansion_and_rejects_invalid_wake() {
    let configured = BTreeMap::from([(
        "codex-bot".to_owned(),
        StaticIdentityConfig {
            secret_env: Some("CODEX_SECRET".to_owned()),
            secret_file: None,
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: vec!["codex".to_owned(), "exec".to_owned(), "handle".to_owned()],
            wake_cooldown_seconds: 45,
            wake_timeout_seconds: 180,
            wake_working_dir: Some(PathBuf::from("~/repos/app")),
        },
    )]);

    let envs = BTreeMap::from([("CODEX_SECRET".to_owned(), "codex-fixed-secret".to_owned())]);
    let resolved = resolve_static_identities_with(
        &configured,
        Some(Path::new("/home/tester")),
        env_reader(envs.clone()),
        file_reader(BTreeMap::new()),
    )
    .unwrap();

    let bot = resolved
        .get(&SessionId::parse("codex-bot").unwrap())
        .unwrap();
    assert_eq!(bot.secret_env.as_deref(), Some("CODEX_SECRET"));
    let wake = bot.wake.as_ref().unwrap();
    assert_eq!(wake.command, vec!["codex", "exec", "handle"]);
    assert_eq!(wake.cooldown_seconds, 45);
    assert_eq!(wake.timeout_seconds, 180);
    assert_eq!(
        wake.working_dir,
        Some(PathBuf::from("/home/tester/repos/app"))
    );

    // Reject NUL byte in wake_command and wake_working_dir.
    let bad_nul = BTreeMap::from([(
        "bad-bot".to_owned(),
        StaticIdentityConfig {
            secret_env: Some("CODEX_SECRET".to_owned()),
            secret_file: None,
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: vec!["codex".to_owned(), "bad\0arg".to_owned()],
            wake_cooldown_seconds: 30,
            wake_timeout_seconds: 300,
            wake_working_dir: None,
        },
    )]);
    let err = resolve_static_identities_with(
        &bad_nul,
        None,
        env_reader(envs),
        file_reader(BTreeMap::new()),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        StaticIdentityResolutionError::InvalidWakeConfig { ref session_id, .. }
            if session_id == "bad-bot"
    ));

    // Reject reserved broker system session ID while allowing normal "agentelegraph" identity.
    let reserved_id = BTreeMap::from([(
        "_broker".to_owned(),
        StaticIdentityConfig {
            secret_env: Some("CODEX_SECRET".to_owned()),
            secret_file: None,
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: Vec::new(),
            wake_cooldown_seconds: 30,
            wake_timeout_seconds: 300,
            wake_working_dir: None,
        },
    )]);
    let reserved_err = resolve_static_identities_with(
        &reserved_id,
        None,
        env_reader(BTreeMap::from([(
            "CODEX_SECRET".to_owned(),
            "secret-value".to_owned(),
        )])),
        file_reader(BTreeMap::new()),
    )
    .unwrap_err();
    assert!(matches!(
        reserved_err,
        StaticIdentityResolutionError::InvalidSessionId { ref session_id, .. }
            if session_id == "_broker"
    ));

    let repo_id = BTreeMap::from([(
        "agentelegraph".to_owned(),
        StaticIdentityConfig {
            secret_env: Some("CODEX_SECRET".to_owned()),
            secret_file: None,
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: Vec::new(),
            wake_cooldown_seconds: 30,
            wake_timeout_seconds: 300,
            wake_working_dir: None,
        },
    )]);
    let resolved_repo = resolve_static_identities_with(
        &repo_id,
        None,
        env_reader(BTreeMap::from([(
            "CODEX_SECRET".to_owned(),
            "secret-value".to_owned(),
        )])),
        file_reader(BTreeMap::new()),
    )
    .unwrap();
    assert!(resolved_repo.contains_key(&SessionId::parse("agentelegraph").unwrap()));
}

#[test]
fn rejects_missing_blank_invalid_and_ambiguous_static_identity_secrets_without_leaking_values() {
    let empty_env = env_reader(BTreeMap::new());
    let empty_files = file_reader(BTreeMap::new());

    // 1. Missing environment variable.
    let missing_env = resolve_static_identities_with(
        &BTreeMap::from([(
            "hank".to_owned(),
            StaticIdentityConfig {
                secret_env: Some("HANK_MISSING".to_owned()),
                secret_file: None,
                description: None,
                allow_takeover: true,
                roles: Vec::new(),
                wake_command: Vec::new(),
                wake_cooldown_seconds: 30,
                wake_timeout_seconds: 300,
                wake_working_dir: None,
            },
        )]),
        None,
        &empty_env,
        &empty_files,
    )
    .unwrap_err();
    assert!(matches!(
        missing_env,
        StaticIdentityResolutionError::MissingEnvVar { ref session_id, ref env_var }
            if session_id == "hank" && env_var == "HANK_MISSING"
    ));

    // 2. Missing secret file.
    let missing_file = resolve_static_identities_with(
        &BTreeMap::from([(
            "hank".to_owned(),
            StaticIdentityConfig {
                secret_env: None,
                secret_file: Some(PathBuf::from("/nonexistent/hank.secret")),
                description: None,
                allow_takeover: true,
                roles: Vec::new(),
                wake_command: Vec::new(),
                wake_cooldown_seconds: 30,
                wake_timeout_seconds: 300,
                wake_working_dir: None,
            },
        )]),
        None,
        &empty_env,
        &empty_files,
    )
    .unwrap_err();
    assert!(matches!(
        missing_file,
        StaticIdentityResolutionError::SecretFileIo { ref session_id, .. }
            if session_id == "hank"
    ));

    // 3. Blank env var value.
    let blank_env = resolve_static_identities_with(
        &BTreeMap::from([(
            "hank".to_owned(),
            StaticIdentityConfig {
                secret_env: Some("HANK_BLANK".to_owned()),
                secret_file: None,
                description: None,
                allow_takeover: true,
                roles: Vec::new(),
                wake_command: Vec::new(),
                wake_cooldown_seconds: 30,
                wake_timeout_seconds: 300,
                wake_working_dir: None,
            },
        )]),
        None,
        env_reader(BTreeMap::from([(
            "HANK_BLANK".to_owned(),
            "   \n".to_owned(),
        )])),
        &empty_files,
    )
    .unwrap_err();
    assert!(matches!(
        blank_env,
        StaticIdentityResolutionError::InvalidSecret {
            ref session_id,
            source: DomainError::InvalidSessionSecret { .. },
            ..
        } if session_id == "hank"
    ));

    // 4. Invalid secret with embedded control character must not leak raw secret value.
    let leaky_bad_secret = "topsecret-part1\x07part2";
    let bad_file = resolve_static_identities_with(
        &BTreeMap::from([(
            "hank".to_owned(),
            StaticIdentityConfig {
                secret_env: None,
                secret_file: Some(PathBuf::from("/secrets/hank")),
                description: None,
                allow_takeover: true,
                roles: Vec::new(),
                wake_command: Vec::new(),
                wake_cooldown_seconds: 30,
                wake_timeout_seconds: 300,
                wake_working_dir: None,
            },
        )]),
        None,
        &empty_env,
        file_reader(BTreeMap::from([(
            PathBuf::from("/secrets/hank"),
            leaky_bad_secret.to_owned(),
        )])),
    )
    .unwrap_err();
    assert!(matches!(
        bad_file,
        StaticIdentityResolutionError::InvalidSecret { .. }
    ));
    let rendered_err = bad_file.to_string();
    assert!(!rendered_err.contains("topsecret-part1"));
    assert!(!rendered_err.contains("part2"));

    // 5. Neither, both, or malformed secret sources (blank, `=`, whitespace, NUL bytes).
    for cfg in [
        StaticIdentityConfig {
            secret_env: None,
            secret_file: None,
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: Vec::new(),
            wake_cooldown_seconds: 30,
            wake_timeout_seconds: 300,
            wake_working_dir: None,
        },
        StaticIdentityConfig {
            secret_env: Some("A".to_owned()),
            secret_file: Some(PathBuf::from("/tmp/a")),
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: Vec::new(),
            wake_cooldown_seconds: 30,
            wake_timeout_seconds: 300,
            wake_working_dir: None,
        },
        StaticIdentityConfig {
            secret_env: Some("HANK=BAD".to_owned()),
            secret_file: None,
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: Vec::new(),
            wake_cooldown_seconds: 30,
            wake_timeout_seconds: 300,
            wake_working_dir: None,
        },
        StaticIdentityConfig {
            secret_env: Some("HANK\0BAD".to_owned()),
            secret_file: None,
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: Vec::new(),
            wake_cooldown_seconds: 30,
            wake_timeout_seconds: 300,
            wake_working_dir: None,
        },
        StaticIdentityConfig {
            secret_env: None,
            secret_file: Some(PathBuf::from("/tmp/hank\0.secret")),
            description: None,
            allow_takeover: true,
            roles: Vec::new(),
            wake_command: Vec::new(),
            wake_cooldown_seconds: 30,
            wake_timeout_seconds: 300,
            wake_working_dir: None,
        },
    ] {
        let err = resolve_static_identities_with(
            &BTreeMap::from([("hank".to_owned(), cfg)]),
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            StaticIdentityResolutionError::InvalidSecretSource { .. }
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn static_identity_takeover_cancels_waiter_and_unregisters_push_channel_and_respects_allow_takeover()
 {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let hank_id = SessionId::parse("hank").unwrap();
    let hank_secret = SessionSecret::parse("hank-fixed-secret").unwrap();
    let locked_id = SessionId::parse("locked-bot").unwrap();
    let locked_secret = SessionSecret::parse("locked-fixed-secret").unwrap();

    let static_identities = BTreeMap::from([
        (
            hank_id.clone(),
            ResolvedStaticIdentity {
                secret: hank_secret.clone(),
                secret_env: None,
                allow_takeover: true,
                description: Some("Default Hank Description".to_owned()),
                roles: BTreeSet::new(),
                wake: None,
            },
        ),
        (
            locked_id.clone(),
            ResolvedStaticIdentity {
                secret: locked_secret.clone(),
                secret_env: None,
                allow_takeover: false,
                description: Some("Locked Bot".to_owned()),
                roles: BTreeSet::new(),
                wake: None,
            },
        ),
    ]);

    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds: 60,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        shipped_display_format(),
    )
    .with_clock(Arc::new(clock.clone()))
    .with_timing_dir(None)
    .with_static_identities(static_identities);

    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);

    // 1. Missing or wrong secret fails even on first registration of a permanent identity.
    for secret in [None, Some("wrong-secret".to_owned())] {
        let err = broker
            .register(
                RegisterParams {
                    session_id: Some("hank".to_owned()),
                    vendor: "claude-code".to_owned(),
                    workspace: "/repo/a".to_owned(),
                    description: None,
                    supports_claude_channel: Some(false),
                    session_secret: secret,
                    mode: Some(RegisterMode::Listen),
                    include_recent_messages: None,
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            BrokerError::Storage(StorageError::Domain(
                DomainError::UnauthorizedSession { .. }
            ))
        ));
    }

    // 2. First authorized registration succeeds, retains configured secret, and uses default description.
    let first = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo/claude".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(hank_secret.as_str().to_owned()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(first.created);
    assert_eq!(first.session_secret, hank_secret.as_str());
    assert_eq!(
        first.session.description.as_deref(),
        Some("Default Hank Description")
    );

    // Register a push subscriber and park a waiter on Hank's old harness.
    let (push_tx, _push_rx) = mpsc::channel(4);
    broker
        .push_channels()
        .register(hank_id.clone(), PushDriver::LocalEventBridge(push_tx));
    assert!(broker.push_channels().has_subscriber(&hank_id));

    let broker_for_wait = broker.clone();
    let secret_for_wait = hank_secret.as_str().to_owned();
    let parked_wait = tokio::spawn(async move {
        broker_for_wait
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("hank".to_owned()),
                    session_secret: Some(secret_for_wait),
                    timeout_seconds: Some(-1),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(broker.hub.has_active_waiter(&hank_id));

    // Unauthorized attempt while active does not disturb the waiter or channel.
    let unauth = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/hijack".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some("bad-secret".to_owned()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        unauth,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));
    assert!(broker.hub.has_active_waiter(&hank_id));
    assert!(broker.push_channels().has_subscriber(&hank_id));

    // 3. Authorized takeover from Codex immediately supersedes waiter + push channel.
    clock.advance_ms(5_000);
    let taken_over = broker
        .register(
            RegisterParams {
                session_id: Some("hank".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/codex".to_owned(),
                description: Some("Codex Hank".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: Some(hank_secret.as_str().to_owned()),
                mode: Some(RegisterMode::OnDemand),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(!taken_over.created);
    assert_eq!(taken_over.session_secret, hank_secret.as_str());
    assert_eq!(
        taken_over.session.vendor,
        ClientVendor::Known(Harness::Codex)
    );
    assert_eq!(taken_over.session.workspace, "/repo/codex");
    assert_eq!(
        taken_over.session.description.as_deref(),
        Some("Codex Hank")
    );
    assert_eq!(taken_over.mode, RegisterMode::OnDemand);

    let (_, wait_resp) = tokio::time::timeout(std::time::Duration::from_secs(2), parked_wait)
        .await
        .expect("superseded waiter must wake immediately on takeover")
        .unwrap();
    assert!(wait_resp.data.cancelled);
    assert!(!broker.push_channels().has_subscriber(&hank_id));

    // 4. `allow_takeover: false` rejects live takeover from a different connection,
    //    allows same bound connection refresh, and allows re-registration after TTL expiry.
    let locked_first = broker
        .register(
            RegisterParams {
                session_id: Some("locked-bot".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo/locked".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(locked_secret.as_str().to_owned()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(locked_first.created);

    // Unbound challenger with matching secret is rejected while session is still live.
    let blocked_takeover = broker
        .register(
            RegisterParams {
                session_id: Some("locked-bot".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/other".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(locked_secret.as_str().to_owned()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        blocked_takeover,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    // Already-bound connection with matching secret refreshes cleanly even with allow_takeover=false.
    let bound_refresh = broker
        .register(
            RegisterParams {
                session_id: Some("locked-bot".to_owned()),
                vendor: "claude-code".to_owned(),
                workspace: "/repo/locked".to_owned(),
                description: Some("Refreshed".to_owned()),
                supports_claude_channel: Some(false),
                session_secret: Some(locked_secret.as_str().to_owned()),
                mode: Some(RegisterMode::OnDemand),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            Some(&super::bound(&locked_id)),
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(!bound_refresh.created);
    assert_eq!(
        bound_refresh.session.description.as_deref(),
        Some("Refreshed")
    );

    // Send a message to locked-bot, advance past TTL, and verify unauthorized hijack still fails
    // while authorized re-registration succeeds and preserves the queued message.
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("hank".to_owned()),
                session_secret: Some(hank_secret.as_str().to_owned()),
                to_session: Some("locked-bot".to_owned()),
                body: "queued for locked-bot".to_owned(),
                ..SendMessageParams::default()
            },
            None,
        )
        .await
        .unwrap();

    clock.advance_ms(60_001);

    let unauth_after_ttl = broker
        .register(
            RegisterParams {
                session_id: Some("locked-bot".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/hijack".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        unauth_after_ttl,
        BrokerError::Storage(StorageError::Domain(
            DomainError::UnauthorizedSession { .. }
        ))
    ));

    let reclaimed_after_ttl = broker
        .register(
            RegisterParams {
                session_id: Some("locked-bot".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/codex".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(locked_secret.as_str().to_owned()),
                mode: Some(RegisterMode::Listen),
                include_recent_messages: None,
                ..RegisterParams::default()
            },
            None,
            None,
        )
        .await
        .unwrap()
        .data;
    assert!(!reclaimed_after_ttl.created);
    assert_eq!(reclaimed_after_ttl.unread_count, 1);
    assert_eq!(
        reclaimed_after_ttl.session.vendor,
        ClientVendor::Known(Harness::Codex)
    );
}
