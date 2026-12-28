use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Mutex, Notify, mpsc};
use tokio_util::sync::CancellationToken;

use crate::broker::{
    BrokerOptions, BrokerService, ENV_WAKE_FROM_SESSION, ENV_WAKE_HOST, ENV_WAKE_MESSAGE_ID,
    ENV_WAKE_PORT, ENV_WAKE_SESSION_ID, ENV_WAKE_THREAD_ID, IdentityWakeState,
    MAX_WAKE_THREAD_ID_BYTES, ManualClock, ProcessWakeExecutor, ResolvedStaticIdentity,
    ResolvedWakeConfig, WakeDecision, WakeDispatchStatus, WakeDispatcher, WakeEndpoint,
    WakeExecutionOutcome, WakeExecutor, WakeReadinessProbe, WakeRequest, WakeSkipReason,
    evaluate_wake_eligibility, is_synthetic_broker_message, sanitize_wake_env_thread_id,
    sibling_secret_env_vars,
};
use crate::channels::PushDriver;
use crate::config::{PolicyConfig, SessionsConfig};
use crate::core::env::{ENV_SERVER_HOST_OVERRIDE, ENV_SERVER_PORT_OVERRIDE};
use crate::core::{
    ALERT_META_KIND_KEY, AckState, BROKER_SYSTEM_SESSION_ID, DeliveryStatus, MessageId,
    MessageRecord, RecipientStatus, RegisterMode, SessionFilter, SessionId, SessionSecret,
    TimestampMs,
};
use crate::protocol::mcp::{RegisterParams, SendMessageParams, WaitForMessageParams};
use crate::storage::InMemoryStore;

use super::shipped_display_format;

#[derive(Debug, Clone)]
enum MockWakeBehavior {
    Immediate(WakeExecutionOutcome),
    PanicOnceThenOk(Arc<AtomicBool>),
    BlockUntilNotified {
        started: Arc<Notify>,
        release: Arc<Notify>,
        cancelled_flag: Arc<Mutex<bool>>,
    },
}

#[derive(Debug, Clone)]
struct MockWakeExecutor {
    calls: Arc<Mutex<Vec<WakeRequest>>>,
    behavior: Arc<Mutex<MockWakeBehavior>>,
}

impl MockWakeExecutor {
    fn immediate() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            behavior: Arc::new(Mutex::new(MockWakeBehavior::Immediate(
                WakeExecutionOutcome::Exited { code: Some(0) },
            ))),
        }
    }

    fn panic_once_then_ok() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            behavior: Arc::new(Mutex::new(MockWakeBehavior::PanicOnceThenOk(Arc::new(
                AtomicBool::new(false),
            )))),
        }
    }

    fn blocking() -> (Self, Arc<Notify>, Arc<Notify>, Arc<Mutex<bool>>) {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let cancelled_flag = Arc::new(Mutex::new(false));
        let exec = Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            behavior: Arc::new(Mutex::new(MockWakeBehavior::BlockUntilNotified {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                cancelled_flag: Arc::clone(&cancelled_flag),
            })),
        };
        (exec, started, release, cancelled_flag)
    }

    async fn recorded_calls(&self) -> Vec<WakeRequest> {
        self.calls.lock().await.clone()
    }
}

impl WakeExecutor for MockWakeExecutor {
    fn execute(
        &self,
        request: WakeRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = WakeExecutionOutcome> + Send>> {
        let calls = Arc::clone(&self.calls);
        let behavior = Arc::clone(&self.behavior);
        Box::pin(async move {
            calls.lock().await.push(request.clone());
            let current = behavior.lock().await.clone();
            match current {
                MockWakeBehavior::Immediate(outcome) => outcome,
                MockWakeBehavior::PanicOnceThenOk(panicked) => {
                    if !panicked.swap(true, Ordering::AcqRel) {
                        panic!("simulated wake executor panic");
                    }
                    WakeExecutionOutcome::Exited { code: Some(0) }
                }
                MockWakeBehavior::BlockUntilNotified {
                    started,
                    release,
                    cancelled_flag,
                } => {
                    started.notify_waiters();
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => {
                            *cancelled_flag.lock().await = true;
                            WakeExecutionOutcome::Cancelled
                        }
                        () = tokio::time::sleep(request.timeout) => {
                            WakeExecutionOutcome::TimedOut
                        }
                        () = release.notified() => {
                            WakeExecutionOutcome::Exited { code: Some(0) }
                        }
                    }
                }
            }
        })
    }
}

fn sample_message(
    id: i64,
    from: &str,
    to: &str,
    thread_id: Option<&str>,
    metadata: BTreeMap<String, String>,
) -> MessageRecord {
    MessageRecord {
        id: MessageId::new(id).unwrap(),
        from_session: SessionId::parse(from).unwrap(),
        to_session: SessionId::parse(to).unwrap(),
        thread_id: thread_id.map(str::to_owned),
        idempotency_key: None,
        body: "secret-body-must-not-leak".to_owned(),
        metadata,
        status: DeliveryStatus::Pending,
        created_at: TimestampMs::new(10_000).unwrap(),
        ack_state: AckState::Unacked,
        ack_updated_at_ms: None,
        ack_note: None,
        require_ack: false,
        ack_timeout_seconds: None,
        ack_deadline_at_ms: None,
        delivery_attempts: 0,
        ack_expired: false,
        unread_alert_at: None,
        unread_alert_sent_at: None,
        ack_expiry_alert_sent_at: None,
        unread_surfaced_at: None,
        unread_resolved_notified_at: None,
        origin_node: None,
        origin_message_id: None,
        envelope_id: None,
    }
}

fn wake_broker_with_policy(
    clock: &ManualClock,
    executor: Arc<dyn WakeExecutor>,
    cooldown_seconds: u64,
    timeout_seconds: u64,
    policy: PolicyConfig,
) -> (BrokerService, SessionSecret) {
    let worker_id = SessionId::parse("worker").unwrap();
    let worker_secret = SessionSecret::parse("worker-fixed-secret").unwrap();
    let vault_id = SessionId::parse("vault").unwrap();
    let vault_secret = SessionSecret::parse("vault-fixed-secret").unwrap();
    let static_identities = BTreeMap::from([
        (
            worker_id,
            ResolvedStaticIdentity {
                secret: worker_secret.clone(),
                secret_env: Some("WORKER_SECRET_ENV".to_owned()),
                allow_takeover: true,
                description: Some("Headless worker".to_owned()),
                roles: BTreeSet::new(),
                wake: Some(ResolvedWakeConfig {
                    command: vec!["/usr/bin/env".to_owned(), "worker-bot".to_owned()],
                    cooldown_seconds,
                    timeout_seconds,
                    working_dir: Some(PathBuf::from("/repo/worker")),
                }),
            },
        ),
        (
            vault_id,
            ResolvedStaticIdentity {
                secret: vault_secret,
                secret_env: Some("VAULT_SECRET_ENV".to_owned()),
                allow_takeover: true,
                description: Some("Sibling vault".to_owned()),
                roles: BTreeSet::from(["secrets".to_owned()]),
                wake: Some(ResolvedWakeConfig {
                    command: vec!["/usr/bin/env".to_owned(), "vault-bot".to_owned()],
                    cooldown_seconds,
                    timeout_seconds,
                    working_dir: None,
                }),
            },
        ),
    ]);
    let options = BrokerOptions::new(
        SessionsConfig {
            ttl_seconds: 3_600,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        shipped_display_format(),
    )
    .with_clock(Arc::new(clock.clone()))
    .with_timing_dir(None)
    .with_static_identities(static_identities)
    .with_policy(policy)
    .with_wake_executor(executor)
    .with_wake_endpoint(WakeEndpoint {
        host: "127.0.0.1".to_owned(),
        port: 7337,
    });
    let broker = BrokerService::with_options(Box::new(InMemoryStore::new()), options);
    (broker, worker_secret)
}

fn wake_broker(
    clock: &ManualClock,
    executor: Arc<dyn WakeExecutor>,
    cooldown_seconds: u64,
    timeout_seconds: u64,
) -> (BrokerService, SessionSecret) {
    wake_broker_with_policy(
        clock,
        executor,
        cooldown_seconds,
        timeout_seconds,
        PolicyConfig::default(),
    )
}

async fn register_coord(broker: &BrokerService) -> String {
    let coord = broker
        .register(
            RegisterParams {
                session_id: Some("coord".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/coord".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: None,
                mode: Some(RegisterMode::SendOnly),
                conversation_id: None,
                metadata: BTreeMap::new(),
                include_recent_messages: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    coord.data.session_secret
}

async fn register_sender_and_worker(
    broker: &BrokerService,
    worker_secret: &SessionSecret,
) -> String {
    let coord_secret = register_coord(broker).await;
    broker
        .register(
            RegisterParams {
                session_id: Some("worker".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/worker".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(worker_secret.as_str().to_owned()),
                mode: Some(RegisterMode::OnDemand),
                conversation_id: None,
                metadata: BTreeMap::new(),
                include_recent_messages: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    coord_secret
}

async fn drain_worker_inbox(broker: &BrokerService, worker_secret: &SessionSecret) -> usize {
    let resp = broker
        .wait_for_message(
            WaitForMessageParams {
                session_id: Some("worker".to_owned()),
                session_secret: Some(worker_secret.as_str().to_owned()),
                timeout_seconds: Some(0),
                ..WaitForMessageParams::default()
            },
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    resp.1.data.messages.len()
}

fn send_to_params(
    coord_secret: &str,
    to_session: &str,
    body: &str,
    thread_id: Option<&str>,
    idempotency_key: Option<&str>,
) -> SendMessageParams {
    SendMessageParams {
        from_session: Some("coord".to_owned()),
        session_secret: Some(coord_secret.to_owned()),
        to_session: Some(to_session.to_owned()),
        to_filter: None,
        min_recipients: None,
        max_recipients: None,
        dry_run: false,
        thread_id: thread_id.map(str::to_owned),
        idempotency_key: idempotency_key.map(str::to_owned),
        body: body.to_owned(),
        metadata: BTreeMap::new(),
        require_ack: None,
        ack_timeout_seconds: None,
        notify_if_unread_after_seconds: Some(0),
        wait_reply_seconds: None,
    }
}

fn send_to_worker_params(
    coord_secret: &str,
    body: &str,
    thread_id: Option<&str>,
    idempotency_key: Option<&str>,
) -> SendMessageParams {
    send_to_params(coord_secret, "worker", body, thread_id, idempotency_key)
}

#[test]
fn pure_wake_eligibility_enforces_anti_loop_idle_single_flight_cooldown_and_env_vars() {
    let cfg = ResolvedWakeConfig {
        command: vec!["codex".to_owned(), "exec".to_owned(), "handle".to_owned()],
        cooldown_seconds: 30,
        timeout_seconds: 120,
        working_dir: Some(PathBuf::from("/repo/app")),
    };
    let ep = WakeEndpoint {
        host: "127.0.0.1".to_owned(),
        port: 7337,
    };
    let now = TimestampMs::new(50_000).unwrap();
    let msg = sample_message(42, "coord", "worker", Some("Deploy"), BTreeMap::new());
    let idle = IdentityWakeState::default();

    // 1. Eligible idle message builds sanitized WakeRequest with host/port + config override env vars.
    let decision = evaluate_wake_eligibility(&msg, Some(&cfg), false, &idle, now, false, Some(&ep));
    let WakeDecision::Trigger(req) = decision else {
        panic!("expected Trigger, got {decision:?}");
    };
    let env_map: BTreeMap<&'static str, String> = req.env_vars().into_iter().collect();
    assert_eq!(
        env_map.get(ENV_WAKE_SESSION_ID).map(String::as_str),
        Some("worker")
    );
    assert_eq!(
        env_map.get(ENV_WAKE_MESSAGE_ID).map(String::as_str),
        Some("42")
    );
    assert_eq!(
        env_map.get(ENV_WAKE_FROM_SESSION).map(String::as_str),
        Some("coord")
    );
    assert_eq!(
        env_map.get(ENV_WAKE_THREAD_ID).map(String::as_str),
        Some("Deploy")
    );
    assert_eq!(
        env_map.get(ENV_WAKE_HOST).map(String::as_str),
        Some("127.0.0.1")
    );
    assert_eq!(env_map.get(ENV_WAKE_PORT).map(String::as_str), Some("7337"));
    assert_eq!(
        env_map.get(ENV_SERVER_HOST_OVERRIDE).map(String::as_str),
        Some("127.0.0.1")
    );
    assert_eq!(
        env_map.get(ENV_SERVER_PORT_OVERRIDE).map(String::as_str),
        Some("7337")
    );
    for value in env_map.values() {
        assert!(!value.contains("secret-body-must-not-leak"));
    }

    // 2. Wildcard bind normalization.
    assert_eq!(
        WakeEndpoint::from_socket_addr(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 7337)),
        WakeEndpoint {
            host: "127.0.0.1".to_owned(),
            port: 7337,
        }
    );
    assert_eq!(
        WakeEndpoint::from_socket_addr(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 8444)),
        WakeEndpoint {
            host: "::1".to_owned(),
            port: 8444,
        }
    );

    // 3. Sibling secret_env isolation preserves target's own secret_env and scrubs siblings.
    let all_secrets = BTreeSet::from(["WORKER_SECRET".to_owned(), "VAULT_SECRET".to_owned()]);
    assert_eq!(
        sibling_secret_env_vars(&all_secrets, Some("WORKER_SECRET")),
        vec!["VAULT_SECRET".to_owned()]
    );
    assert_eq!(
        sibling_secret_env_vars(&all_secrets, None),
        vec!["VAULT_SECRET".to_owned(), "WORKER_SECRET".to_owned()]
    );

    // 4. Thread ID sanitization strips control chars (including NUL/CRLF/ESC) and caps at 256 bytes.
    assert_eq!(
        sanitize_wake_env_thread_id(Some("  deploy\0\r\n\x1b[31mok  ")).as_deref(),
        Some("deploy[31mok")
    );
    assert_eq!(sanitize_wake_env_thread_id(Some("\0\r\n\t")), None);
    let huge = "é".repeat(200); // 400 UTF-8 bytes
    let sanitized_huge = sanitize_wake_env_thread_id(Some(&huge)).unwrap();
    assert!(sanitized_huge.len() <= MAX_WAKE_THREAD_ID_BYTES);
    assert!(sanitized_huge.chars().all(|c| c == 'é'));

    // 5. Active listener suppresses wake.
    assert_eq!(
        evaluate_wake_eligibility(&msg, Some(&cfg), true, &idle, now, false, Some(&ep)),
        WakeDecision::Skip(WakeSkipReason::ActiveListener)
    );

    // 6. Synthetic broker system sender or `agentelegraph.kind` metadata suppresses wake.
    let system_msg = sample_message(
        43,
        BROKER_SYSTEM_SESSION_ID,
        "worker",
        None,
        BTreeMap::new(),
    );
    assert!(is_synthetic_broker_message(&system_msg));
    assert_eq!(
        evaluate_wake_eligibility(&system_msg, Some(&cfg), false, &idle, now, false, None),
        WakeDecision::Skip(WakeSkipReason::SyntheticMessage)
    );

    let meta_alert = sample_message(
        44,
        "coord",
        "worker",
        None,
        BTreeMap::from([(
            ALERT_META_KIND_KEY.to_owned(),
            "unread_timeout_alert".to_owned(),
        )]),
    );
    assert!(is_synthetic_broker_message(&meta_alert));
    assert_eq!(
        evaluate_wake_eligibility(&meta_alert, Some(&cfg), false, &idle, now, false, None),
        WakeDecision::Skip(WakeSkipReason::SyntheticMessage)
    );

    // 7. Single-flight suppresses while in_flight.
    let in_flight_state = IdentityWakeState {
        in_flight: true,
        last_triggered_at: Some(TimestampMs::new(1_000).unwrap()),
        pending_followup: None,
        followup_generation: 0,
        timer_scheduled: false,
    };
    assert_eq!(
        evaluate_wake_eligibility(&msg, Some(&cfg), false, &in_flight_state, now, false, None),
        WakeDecision::Skip(WakeSkipReason::InFlight)
    );

    // 8. Cooldown suppresses until elapsed_ms >= cooldown_seconds * 1000.
    let cooling_state = IdentityWakeState {
        in_flight: false,
        last_triggered_at: Some(TimestampMs::new(20_001).unwrap()),
        pending_followup: None,
        followup_generation: 0,
        timer_scheduled: false,
    };
    assert_eq!(
        evaluate_wake_eligibility(&msg, Some(&cfg), false, &cooling_state, now, false, None),
        WakeDecision::Skip(WakeSkipReason::Cooldown)
    );
    let ready_state = IdentityWakeState {
        in_flight: false,
        last_triggered_at: Some(TimestampMs::new(20_000).unwrap()),
        pending_followup: None,
        followup_generation: 0,
        timer_scheduled: false,
    };
    assert!(matches!(
        evaluate_wake_eligibility(&msg, Some(&cfg), false, &ready_state, now, false, None),
        WakeDecision::Trigger(_)
    ));

    // 9. Shutdown suppresses wake.
    assert_eq!(
        evaluate_wake_eligibility(&msg, Some(&cfg), false, &idle, now, true, None),
        WakeDecision::Skip(WakeSkipReason::ShuttingDown)
    );
}

#[tokio::test]
async fn idle_direct_and_filtered_sends_trigger_wake_and_deduplicated_retry_does_not() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let executor = MockWakeExecutor::immediate();
    let (broker, worker_secret) = wake_broker(&clock, Arc::new(executor.clone()), 30, 300);
    let coord_secret = register_sender_and_worker(&broker, &worker_secret).await;

    // 1. Direct send to idle worker wakes it and scrubs sibling VAULT_SECRET_ENV (not WORKER_SECRET_ENV).
    broker
        .send_message(
            send_to_worker_params(&coord_secret, "first task", Some("T1"), Some("idem-1")),
            None,
        )
        .await
        .unwrap();
    broker.drain_wake_tasks().await;

    let calls = executor.recorded_calls().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].session_id.as_str(), "worker");
    assert_eq!(calls[0].from_session.as_str(), "coord");
    assert_eq!(calls[0].thread_id.as_deref(), Some("T1"));
    assert_eq!(calls[0].working_dir, Some(PathBuf::from("/repo/worker")));
    assert_eq!(calls[0].scrub_env_vars, vec!["VAULT_SECRET_ENV".to_owned()]);

    // 2. Advance past cooldown, send deduplicated idempotent retry -> must NOT trigger wake.
    clock.advance_secs(60);
    let dup = broker
        .send_message(
            send_to_worker_params(&coord_secret, "first task", Some("T1"), Some("idem-1")),
            None,
        )
        .await
        .unwrap();
    assert!(dup.data.deduplicated);
    broker.drain_wake_tasks().await;
    assert_eq!(executor.recorded_calls().await.len(), 1);

    // 3. Filtered fan-out with dry_run: true must NOT trigger wake.
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("coord".to_owned()),
                session_secret: Some(coord_secret.clone()),
                to_session: None,
                to_filter: Some(SessionFilter {
                    session_id: Some("worker".to_owned()),
                    ..SessionFilter::default()
                }),
                min_recipients: Some(1),
                max_recipients: Some(5),
                dry_run: true,
                thread_id: Some("DryRun".to_owned()),
                idempotency_key: None,
                body: "dry run".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: None,
                ack_timeout_seconds: None,
                notify_if_unread_after_seconds: Some(0),
                wait_reply_seconds: None,
            },
            None,
        )
        .await
        .unwrap();
    broker.drain_wake_tasks().await;
    assert_eq!(executor.recorded_calls().await.len(), 1);

    // 4. Filtered fan-out (dry_run: false) to idle worker triggers wake once outside cooldown.
    broker
        .send_message(
            SendMessageParams {
                from_session: Some("coord".to_owned()),
                session_secret: Some(coord_secret),
                to_session: None,
                to_filter: Some(SessionFilter {
                    session_id: Some("worker".to_owned()),
                    ..SessionFilter::default()
                }),
                min_recipients: Some(1),
                max_recipients: Some(5),
                dry_run: false,
                thread_id: Some("Broadcast".to_owned()),
                idempotency_key: None,
                body: "broadcast task".to_owned(),
                metadata: BTreeMap::new(),
                require_ack: None,
                ack_timeout_seconds: None,
                notify_if_unread_after_seconds: Some(0),
                wait_reply_seconds: None,
            },
            None,
        )
        .await
        .unwrap();
    broker.drain_wake_tasks().await;

    let calls = executor.recorded_calls().await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].thread_id.as_deref(), Some("Broadcast"));
}

#[tokio::test]
async fn cold_start_direct_send_wakes_unregistered_static_identity_and_preserves_queue_on_register()
{
    let clock = ManualClock::from_millis(10_000).unwrap();
    let executor = MockWakeExecutor::immediate();
    let (broker, worker_secret) = wake_broker(&clock, Arc::new(executor.clone()), 30, 300);
    let coord_secret = register_coord(&broker).await;

    // Empty body must fail validation BEFORE seeding any dormant row or waking.
    let empty_err = broker
        .send_message(
            send_to_worker_params(&coord_secret, "   ", None, None),
            None,
        )
        .await
        .unwrap_err();
    assert!(empty_err.to_string().contains("empty"), "err: {empty_err}");
    broker.drain_wake_tasks().await;
    assert!(executor.recorded_calls().await.is_empty());

    // Send directly to `worker` BEFORE `worker` has ever called `register`.
    let sent = broker
        .send_message(
            send_to_worker_params(&coord_secret, "cold start task", Some("ColdStart"), None),
            None,
        )
        .await
        .unwrap();
    assert_eq!(sent.data.recipient_status, Some(RecipientStatus::Stale));
    broker.drain_wake_tasks().await;

    let calls = executor.recorded_calls().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].session_id.as_str(), "worker");

    // Woken bot now calls `register` with its pre-provisioned secret and drains the queued message.
    let reg = broker
        .register(
            RegisterParams {
                session_id: Some("worker".to_owned()),
                vendor: "codex".to_owned(),
                workspace: "/repo/worker".to_owned(),
                description: None,
                supports_claude_channel: Some(false),
                session_secret: Some(worker_secret.as_str().to_owned()),
                mode: Some(RegisterMode::OnDemand),
                conversation_id: None,
                metadata: BTreeMap::new(),
                include_recent_messages: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(reg.data.unread_count, 1);
    assert_eq!(drain_worker_inbox(&broker, &worker_secret).await, 1);
}

#[tokio::test]
async fn policy_denied_send_never_triggers_wake_and_multi_identity_wakes_are_independent() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let executor = MockWakeExecutor::immediate();
    let deny_all = PolicyConfig {
        enforce: true,
        grants: Vec::new(),
    };
    let (locked_broker, locked_secret) =
        wake_broker_with_policy(&clock, Arc::new(executor.clone()), 30, 300, deny_all);
    let coord_secret = register_sender_and_worker(&locked_broker, &locked_secret).await;

    let err = locked_broker
        .send_message(
            send_to_worker_params(&coord_secret, "denied", None, None),
            None,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("policy"), "err: {err}");
    locked_broker.drain_wake_tasks().await;
    assert!(executor.recorded_calls().await.is_empty());

    // Multi-identity independence: `worker` in flight does not block waking `vault`.
    let (blocking_exec, started, release, _) = MockWakeExecutor::blocking();
    let (open_broker, worker_secret) =
        wake_broker(&clock, Arc::new(blocking_exec.clone()), 30, 300);
    let open_coord_secret = register_sender_and_worker(&open_broker, &worker_secret).await;

    let started_worker = started.notified();
    tokio::pin!(started_worker);
    started_worker.as_mut().enable();
    open_broker
        .send_message(
            send_to_worker_params(&open_coord_secret, "hold worker", None, None),
            None,
        )
        .await
        .unwrap();
    started_worker.await;

    // While `worker` is in flight, cold-start send to `vault` wakes `vault` independently.
    let started_vault = started.notified();
    tokio::pin!(started_vault);
    started_vault.as_mut().enable();
    open_broker
        .send_message(
            send_to_params(&open_coord_secret, "vault", "wake vault", None, None),
            None,
        )
        .await
        .unwrap();
    started_vault.await;
    assert_eq!(open_broker.in_flight_wake_count().await, 2);

    release.notify_waiters();
    open_broker.drain_wake_tasks().await;
    assert_eq!(blocking_exec.recorded_calls().await.len(), 2);
}

#[tokio::test]
async fn active_waiter_and_claude_push_channel_suppress_wake() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let executor = MockWakeExecutor::immediate();
    let (broker, worker_secret) = wake_broker(&clock, Arc::new(executor.clone()), 1, 300);
    let coord_secret = register_sender_and_worker(&broker, &worker_secret).await;

    // 1. Park an active `wait_for_message` listener on `worker`.
    let waiter_broker = broker.clone();
    let waiter_secret = worker_secret.as_str().to_owned();
    let waiter_task = tokio::spawn(async move {
        waiter_broker
            .wait_for_message(
                WaitForMessageParams {
                    session_id: Some("worker".to_owned()),
                    session_secret: Some(waiter_secret),
                    timeout_seconds: Some(30),
                    ..WaitForMessageParams::default()
                },
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    while !broker.has_active_listener(&SessionId::parse("worker").unwrap()) {
        tokio::task::yield_now().await;
    }

    broker
        .send_message(
            send_to_worker_params(&coord_secret, "handled by waiter", None, None),
            None,
        )
        .await
        .unwrap();
    let _ = waiter_task.await.unwrap();
    broker.drain_wake_tasks().await;
    assert!(
        executor.recorded_calls().await.is_empty(),
        "active waiter must suppress wake_command"
    );

    // 2. Register an active push channel subscriber on `worker`.
    let (tx, mut rx) = mpsc::channel(4);
    broker.push_channels().register(
        SessionId::parse("worker").unwrap(),
        PushDriver::LocalEventBridge(tx),
    );

    clock.advance_secs(10);
    broker
        .send_message(
            send_to_worker_params(&coord_secret, "handled by push channel", None, None),
            None,
        )
        .await
        .unwrap();
    let pushed = rx.recv().await;
    assert!(pushed.is_some());
    broker.drain_wake_tasks().await;
    assert!(
        executor.recorded_calls().await.is_empty(),
        "active push channel must suppress wake_command"
    );
}

#[tokio::test]
async fn in_flight_arrival_triggers_deferred_followup_when_unread_and_skips_when_already_drained() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let (executor, started, release, _) = MockWakeExecutor::blocking();
    let (broker, worker_secret) = wake_broker(&clock, Arc::new(executor.clone()), 1, 300);
    let coord_secret = register_sender_and_worker(&broker, &worker_secret).await;

    // Case A: M1 triggers wake; worker drains M1; M2 arrives while wake is still exiting.
    let started_1 = started.notified();
    tokio::pin!(started_1);
    started_1.as_mut().enable();
    broker
        .send_message(send_to_worker_params(&coord_secret, "M1", None, None), None)
        .await
        .unwrap();
    started_1.await;
    assert_eq!(drain_worker_inbox(&broker, &worker_secret).await, 1);

    // Advance clock past 1s cooldown while M1's wake is still in flight; M2 arrives and coalesces.
    clock.advance_secs(5);
    broker
        .send_message(send_to_worker_params(&coord_secret, "M2", None, None), None)
        .await
        .unwrap();
    assert_eq!(executor.recorded_calls().await.len(), 1);

    // M1's wake exits -> deferred follow-up sees M2 still pending and spawns wake #2!
    let started_2 = started.notified();
    tokio::pin!(started_2);
    started_2.as_mut().enable();
    release.notify_waiters();
    started_2.await;
    assert_eq!(executor.recorded_calls().await.len(), 2);

    // Case B: M3 arrives while wake #2 is in flight, but worker drains M2+M3 BEFORE wake #2 exits.
    clock.advance_secs(5);
    broker
        .send_message(send_to_worker_params(&coord_secret, "M3", None, None), None)
        .await
        .unwrap();
    assert_eq!(drain_worker_inbox(&broker, &worker_secret).await, 2);

    // Wake #2 exits -> deferred follow-up sees 0 pending messages and does NOT spawn wake #3.
    release.notify_waiters();
    broker.drain_wake_tasks().await;
    assert_eq!(executor.recorded_calls().await.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn cooldown_arrival_arms_single_timer_and_wakes_once_cooldown_elapses() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let executor = MockWakeExecutor::immediate();
    let (broker, worker_secret) = wake_broker(&clock, Arc::new(executor.clone()), 30, 300);
    let coord_secret = register_sender_and_worker(&broker, &worker_secret).await;

    // 1. M1 triggers wake #1 at t=10s and worker drains M1.
    broker
        .send_message(send_to_worker_params(&coord_secret, "M1", None, None), None)
        .await
        .unwrap();
    broker.drain_wake_tasks().await;
    assert_eq!(executor.recorded_calls().await.len(), 1);
    assert_eq!(drain_worker_inbox(&broker, &worker_secret).await, 1);

    // 2. M2 and M3 arrive at t=20s (10s into 30s cooldown) -> suppressed immediately, single timer armed for 20s.
    clock.advance_secs(10);
    broker
        .send_message(send_to_worker_params(&coord_secret, "M2", None, None), None)
        .await
        .unwrap();
    broker
        .send_message(send_to_worker_params(&coord_secret, "M3", None, None), None)
        .await
        .unwrap();
    broker.drain_wake_tasks().await;
    assert_eq!(executor.recorded_calls().await.len(), 1);

    // 3. Yield once so the spawned cooldown timer registers its 20s sleep, then advance 20s.
    tokio::task::yield_now().await;
    clock.advance_secs(20);
    tokio::time::advance(Duration::from_secs(20)).await;
    for _ in 0..32 {
        if executor.recorded_calls().await.len() == 2 {
            break;
        }
        tokio::task::yield_now().await;
    }
    broker.drain_wake_tasks().await;
    assert_eq!(executor.recorded_calls().await.len(), 2);

    // 4. Verify cooldown timer skips when unread messages were already drained before expiry.
    assert_eq!(drain_worker_inbox(&broker, &worker_secret).await, 2);
    clock.advance_secs(10);
    broker
        .send_message(send_to_worker_params(&coord_secret, "M4", None, None), None)
        .await
        .unwrap();
    tokio::task::yield_now().await;
    assert_eq!(drain_worker_inbox(&broker, &worker_secret).await, 1);
    clock.advance_secs(20);
    tokio::time::advance(Duration::from_secs(20)).await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    broker.drain_wake_tasks().await;
    assert_eq!(
        executor.recorded_calls().await.len(),
        2,
        "cooldown timer must not double-wake when M4 was already drained"
    );

    broker.shutdown_wake_tasks().await;
}

#[tokio::test]
async fn panicking_wake_executor_releases_in_flight_guard_for_subsequent_wakes() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let executor = MockWakeExecutor::panic_once_then_ok();
    let (broker, worker_secret) = wake_broker(&clock, Arc::new(executor.clone()), 1, 300);
    let coord_secret = register_sender_and_worker(&broker, &worker_secret).await;

    // First send panics inside MockWakeExecutor; RAII InFlightGuard must clear `in_flight`.
    broker
        .send_message(
            send_to_worker_params(&coord_secret, "panic 1", None, None),
            None,
        )
        .await
        .unwrap();
    broker.drain_wake_tasks().await;
    assert_eq!(broker.in_flight_wake_count().await, 0);
    assert_eq!(executor.recorded_calls().await.len(), 1);

    // Second send after cooldown succeeds cleanly without wedging.
    clock.advance_secs(5);
    broker
        .send_message(
            send_to_worker_params(&coord_secret, "recover 2", None, None),
            None,
        )
        .await
        .unwrap();
    broker.drain_wake_tasks().await;
    assert_eq!(executor.recorded_calls().await.len(), 2);
}

#[tokio::test]
async fn anti_loop_suppresses_synthetic_metadata_messages_sent_through_broker() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let executor = MockWakeExecutor::immediate();
    let (broker, worker_secret) = wake_broker(&clock, Arc::new(executor.clone()), 1, 300);
    let coord_secret = register_sender_and_worker(&broker, &worker_secret).await;

    let mut params = send_to_worker_params(&coord_secret, "synthetic alert", None, None);
    params.metadata.insert(
        ALERT_META_KIND_KEY.to_owned(),
        "unread_timeout_alert".to_owned(),
    );
    let err = broker.send_message(params, None).await.unwrap_err();
    assert!(
        matches!(
            err,
            crate::broker::BrokerError::Domain(
                crate::core::DomainError::InvalidMessageMetadata { .. }
            )
        ),
        "expected InvalidMessageMetadata for reserved agentelegraph.kind key, got: {err:?}"
    );
    broker.drain_wake_tasks().await;

    assert!(
        executor.recorded_calls().await.is_empty(),
        "rejected messages with agentelegraph.kind metadata must never trigger wake_command"
    );
}

#[tokio::test(start_paused = true)]
async fn wake_timeout_terminates_hung_invocation_and_clears_in_flight_state() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let (executor, started, _release, _cancelled) = MockWakeExecutor::blocking();
    let shutdown = CancellationToken::new();
    let dispatcher = WakeDispatcher::new(Arc::new(executor.clone()), None, shutdown);
    let cfg = ResolvedWakeConfig {
        command: vec!["slow-bot".to_owned()],
        cooldown_seconds: 1,
        timeout_seconds: 5,
        working_dir: None,
    };
    let msg = sample_message(1, "coord", "worker", None, BTreeMap::new());

    let started_fut = started.notified();
    tokio::pin!(started_fut);
    started_fut.as_mut().enable();
    assert_eq!(
        dispatcher
            .maybe_wake(&msg, Some(&cfg), false, clock.current())
            .await,
        WakeDispatchStatus::Triggered
    );
    started_fut.await;
    assert_eq!(dispatcher.in_flight_count().await, 1);

    // Advance paused tokio time past the 5s wake timeout.
    tokio::time::advance(Duration::from_secs(6)).await;
    dispatcher.drain_tasks().await;
    assert_eq!(dispatcher.in_flight_count().await, 0);
}

#[tokio::test]
async fn broker_shutdown_cancels_in_flight_wake_and_drains_tasks_cleanly() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let (executor, started, _release, cancelled_flag) = MockWakeExecutor::blocking();
    let (broker, worker_secret) = wake_broker(&clock, Arc::new(executor.clone()), 1, 300);
    let coord_secret = register_sender_and_worker(&broker, &worker_secret).await;

    let started_fut = started.notified();
    tokio::pin!(started_fut);
    started_fut.as_mut().enable();
    broker
        .send_message(
            send_to_worker_params(&coord_secret, "in-flight during shutdown", None, None),
            None,
        )
        .await
        .unwrap();
    started_fut.await;
    assert_eq!(broker.in_flight_wake_count().await, 1);

    let _ = broker.begin_shutdown();
    broker.shutdown_wake_tasks().await;

    assert!(
        *cancelled_flag.lock().await,
        "in-flight wake must receive cancellation signal on broker shutdown"
    );
    assert_eq!(broker.in_flight_wake_count().await, 0);
}

#[tokio::test]
async fn real_process_wake_executor_handles_timeout_cancel_and_adversarial_thread_id() {
    let exec = ProcessWakeExecutor;

    // 1. Timeout terminates real sleeping child process promptly.
    let timeout_req = WakeRequest {
        session_id: SessionId::parse("worker").unwrap(),
        message_id: MessageId::new(1).unwrap(),
        from_session: SessionId::parse("coord").unwrap(),
        thread_id: Some("bad\0thread\nwith\rcontrol".to_owned()),
        command: vec!["/bin/sleep".to_owned(), "30".to_owned()],
        working_dir: None,
        timeout: Duration::from_millis(100),
        endpoint: None,
        scrub_env_vars: vec!["VAULT_SECRET".to_owned()],
    };
    let timeout_outcome = exec.execute(timeout_req, CancellationToken::new()).await;
    assert_eq!(timeout_outcome, WakeExecutionOutcome::TimedOut);

    // 2. Cancellation terminates real sleeping child process promptly.
    let cancel_token = CancellationToken::new();
    let cancel_req = WakeRequest {
        session_id: SessionId::parse("worker").unwrap(),
        message_id: MessageId::new(2).unwrap(),
        from_session: SessionId::parse("coord").unwrap(),
        thread_id: None,
        command: vec!["/bin/sleep".to_owned(), "30".to_owned()],
        working_dir: None,
        timeout: Duration::from_secs(30),
        endpoint: None,
        scrub_env_vars: Vec::new(),
    };
    let cancel_trigger = cancel_token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel_trigger.cancel();
    });
    let cancel_outcome = exec.execute(cancel_req, cancel_token).await;
    assert_eq!(cancel_outcome, WakeExecutionOutcome::Cancelled);

    // 3. Adversarial NUL-containing thread_id spawns cleanly (sanitized before execve).
    let nul_req = WakeRequest {
        session_id: SessionId::parse("worker").unwrap(),
        message_id: MessageId::new(3).unwrap(),
        from_session: SessionId::parse("coord").unwrap(),
        thread_id: Some("safe\0injected".to_owned()),
        command: vec!["/usr/bin/true".to_owned()],
        working_dir: None,
        timeout: Duration::from_secs(5),
        endpoint: None,
        scrub_env_vars: Vec::new(),
    };
    let nul_outcome = exec.execute(nul_req, CancellationToken::new()).await;
    assert_eq!(nul_outcome, WakeExecutionOutcome::Exited { code: Some(0) });
}

#[derive(Debug)]
struct BlockingProbe {
    clock: ManualClock,
    probe_entered: Arc<Notify>,
    probe_release: Arc<Notify>,
    first_probe_done: Arc<AtomicBool>,
}

impl WakeReadinessProbe for BlockingProbe {
    fn has_pending_messages(
        &self,
        _session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        let entered = Arc::clone(&self.probe_entered);
        let release = Arc::clone(&self.probe_release);
        let first_done = Arc::clone(&self.first_probe_done);
        Box::pin(async move {
            if !first_done.swap(true, Ordering::AcqRel) {
                entered.notify_waiters();
                release.notified().await;
                // Simulate stale empty probe (M2 was already drained before M3 arrived).
                false
            } else {
                // Subsequent cooldown timer probe observes M3 still pending.
                true
            }
        })
    }

    fn has_active_listener(&self, _session_id: &SessionId) -> bool {
        false
    }

    fn now_ms(&self) -> Option<TimestampMs> {
        Some(self.clock.current())
    }
}

#[tokio::test(start_paused = true)]
async fn concurrent_arrival_during_followup_probe_is_not_clobbered_by_stale_empty_probe() {
    let clock = ManualClock::from_millis(10_000).unwrap();
    let (executor, started, release_exec, _) = MockWakeExecutor::blocking();
    let probe_entered = Arc::new(Notify::new());
    let probe_release = Arc::new(Notify::new());
    let probe = Arc::new(BlockingProbe {
        clock: clock.clone(),
        probe_entered: Arc::clone(&probe_entered),
        probe_release: Arc::clone(&probe_release),
        first_probe_done: Arc::new(AtomicBool::new(false)),
    });
    let dispatcher = WakeDispatcher::with_context(
        Arc::new(executor.clone()),
        None,
        BTreeSet::new(),
        Some(probe),
        CancellationToken::new(),
    );
    let cfg = ResolvedWakeConfig {
        command: vec!["worker-bot".to_owned()],
        cooldown_seconds: 30,
        timeout_seconds: 300,
        working_dir: None,
    };

    // 1. M1 triggers wake #1 at t=10s; M2 arrives while wake #1 is in flight (sets pending_followup gen=1).
    let started_1 = started.notified();
    tokio::pin!(started_1);
    started_1.as_mut().enable();
    assert_eq!(
        dispatcher
            .maybe_wake(
                &sample_message(1, "coord", "worker", None, BTreeMap::new()),
                Some(&cfg),
                false,
                clock.current(),
            )
            .await,
        WakeDispatchStatus::Triggered
    );
    started_1.await;
    assert_eq!(
        dispatcher
            .maybe_wake(
                &sample_message(2, "coord", "worker", None, BTreeMap::new()),
                Some(&cfg),
                false,
                clock.current(),
            )
            .await,
        WakeDispatchStatus::Skipped(WakeSkipReason::InFlight)
    );

    // 2. Wake #1 finishes and pauses inside `probe.has_pending_messages().await` (probed_generation = 1).
    let entered_fut = probe_entered.notified();
    tokio::pin!(entered_fut);
    entered_fut.as_mut().enable();
    release_exec.notify_waiters();
    entered_fut.await;

    // 3. While wake #1's probe is suspended, M3 arrives during cooldown at t=20s (bumps gen=2, arms 20s timer).
    clock.advance_secs(10);
    assert_eq!(
        dispatcher
            .maybe_wake(
                &sample_message(3, "coord", "worker", None, BTreeMap::new()),
                Some(&cfg),
                false,
                clock.current(),
            )
            .await,
        WakeDispatchStatus::Skipped(WakeSkipReason::Cooldown)
    );

    // 4. Release wake #1's stale `false` probe -> MUST NOT clobber M3's gen=2 pending_followup!
    probe_release.notify_waiters();
    tokio::task::yield_now().await;

    // 5. Advance 20s so M3's cooldown timer fires -> must trigger wake #2 for M3!
    clock.advance_secs(20);
    tokio::time::advance(Duration::from_secs(20)).await;
    let started_2 = started.notified();
    tokio::pin!(started_2);
    started_2.as_mut().enable();
    for _ in 0..32 {
        if executor.recorded_calls().await.len() == 2 {
            break;
        }
        tokio::task::yield_now().await;
    }
    release_exec.notify_waiters();
    dispatcher.drain_tasks().await;
    let calls = executor.recorded_calls().await;
    assert_eq!(calls.len(), 2, "M3 must not be clobbered by stale probe");
    assert_eq!(calls[1].message_id, MessageId::new(3).unwrap());
    dispatcher.shutdown().await;
}
