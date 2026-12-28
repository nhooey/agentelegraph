//! Startup resolution for `node` and `federation` configuration into an immutable,
//! redacted in-memory [`ResolvedFederationConfig`] held by [`super::BrokerService`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use url::Url;

use crate::config::{
    FederationConfig, FederationMode, FederationPeerConfig, NodeConfig, SecretResolveError,
    parse_peer_url, resolve_secret_with, validate_federation_relay_alias,
    validate_federation_settings,
};
use crate::core::{DomainError, NodeId, SessionSecret};

/// Startup-resolved remote federation peer held in memory by [`super::BrokerService`].
///
/// `Debug` redacts the shared secret through [`SessionSecret`]'s redacted implementation, and
/// validated peer URLs never contain embedded userinfo credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFederationPeer {
    /// Validated remote peer node identifier.
    pub node_id: NodeId,
    /// Validated base `http://` or `https://` endpoint URL for this peer.
    pub url: Url,
    /// Constant-time-comparable shared bearer secret resolved from env or file.
    pub secret: SessionSecret,
    /// Optional environment variable name that supplied `secret` (never the secret value itself).
    pub secret_env: Option<String>,
    /// Optional explicit fallback relay peer node ID used when direct delivery fails.
    pub via: Option<NodeId>,
    /// Whether this peer is trusted to relay envelopes originating from `relay_for_nodes`.
    pub trusted_relay: bool,
    /// Allow-list of origin node IDs this trusted relay may forward on behalf of.
    pub relay_for_nodes: BTreeSet<NodeId>,
}

impl ResolvedFederationPeer {
    /// Returns `true` when `candidate` matches this peer's resolved secret in constant time.
    #[must_use]
    pub fn authenticates_secret(&self, candidate: &SessionSecret) -> bool {
        self.secret.constant_time_eq(candidate)
    }

    /// Returns `true` when this peer is a trusted relay allowed to forward envelopes
    /// originating from `origin_node`.
    #[must_use]
    pub fn allows_relay_origin(&self, origin_node: &NodeId) -> bool {
        self.trusted_relay && self.relay_for_nodes.contains(origin_node)
    }
}

/// Immutable startup-resolved federation configuration held in memory by [`super::BrokerService`].
///
/// Constructed only when `federation.mode` is `peer` or `relay`; single-host daemons running with
/// `federation.mode: disabled` leave `BrokerOptions::federation` as `None`.
///
/// `Debug` redacts all peer secrets through [`SessionSecret`]'s redacted implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFederationConfig {
    /// Validated local node identifier (`node.id`).
    pub local_node: NodeId,
    /// Active federation operating mode (`FederationMode::Peer` or `FederationMode::Relay`).
    pub mode: FederationMode,
    /// Resolved remote peers keyed by their validated [`NodeId`].
    pub peers: BTreeMap<NodeId, ResolvedFederationPeer>,
    /// Optional default fallback relay peer node ID.
    pub default_relay: Option<NodeId>,
    /// Maximum number of peers forwarded concurrently by the background outbox worker.
    pub max_concurrent_peers: usize,
    /// Per-request HTTP timeout in milliseconds for outbound federation requests.
    pub request_timeout_ms: u64,
    /// Initial exponential backoff delay in milliseconds after a retryable peer failure.
    pub initial_backoff_ms: u64,
    /// Maximum exponential backoff delay in milliseconds between retries.
    pub max_backoff_ms: u64,
    /// Periodic interval in seconds between outbound relay pull sweeps.
    pub relay_pull_interval_seconds: u64,
}

impl ResolvedFederationConfig {
    /// Returns `true` when this daemon operates in `federation.mode: relay`.
    #[must_use]
    pub const fn is_relay(&self) -> bool {
        matches!(self.mode, FederationMode::Relay)
    }

    /// Looks up a configured remote peer by its validated [`NodeId`].
    #[must_use]
    pub fn peer(&self, node_id: &NodeId) -> Option<&ResolvedFederationPeer> {
        self.peers.get(node_id)
    }

    /// Resolves the fallback relay peer for `target` (preferring the peer's explicit `via`, then
    /// `default_relay` when it does not refer to `target` itself; always `None` for `local_node`).
    #[must_use]
    pub fn fallback_relay_for(&self, target: &NodeId) -> Option<&NodeId> {
        if target == &self.local_node {
            return None;
        }
        if let Some(peer) = self.peers.get(target)
            && let Some(via) = &peer.via
        {
            return Some(via);
        }
        self.default_relay.as_ref().filter(|relay| *relay != target)
    }

    /// Returns the configured per-request HTTP timeout as a [`Duration`].
    #[must_use]
    pub const fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }

    /// Returns the configured initial exponential backoff delay as a [`Duration`].
    #[must_use]
    pub const fn initial_backoff(&self) -> Duration {
        Duration::from_millis(self.initial_backoff_ms)
    }

    /// Returns the configured maximum exponential backoff delay as a [`Duration`].
    #[must_use]
    pub const fn max_backoff(&self) -> Duration {
        Duration::from_millis(self.max_backoff_ms)
    }

    /// Returns the configured periodic relay pull interval as a [`Duration`].
    #[must_use]
    pub const fn relay_pull_interval(&self) -> Duration {
        Duration::from_secs(self.relay_pull_interval_seconds)
    }
}

/// Typed startup error returned when resolving `node` and `federation` configuration.
///
/// Error messages never include raw secret values or embedded URL credentials.
#[derive(Debug, thiserror::Error)]
pub enum FederationResolutionError {
    #[error("federation mode `{mode}` requires `node.id` to be configured")]
    MissingLocalNodeId { mode: FederationMode },
    #[error("invalid local `node.id` {node_id:?}: {reason}")]
    InvalidLocalNodeId { node_id: String, reason: String },
    #[error("federation peer {peer_id:?} has invalid node_id: {reason}")]
    InvalidPeerNodeId { peer_id: String, reason: String },
    #[error("federation peer {peer_id:?} must not equal local `node.id`")]
    SelfPeer { peer_id: String },
    #[error("federation peer {peer_id:?} has invalid url {url:?}: {reason}")]
    InvalidPeerUrl {
        peer_id: String,
        url: String,
        reason: String,
    },
    #[error("federation peer {peer_id:?} has invalid secret source: {reason}")]
    InvalidSecretSource { peer_id: String, reason: String },
    #[error("federation peer {peer_id:?} references missing environment variable {env_var:?}")]
    MissingEnvVar { peer_id: String, env_var: String },
    #[error("federation peer {peer_id:?} failed to read secret file {path}: {source}")]
    SecretFileIo {
        peer_id: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("federation peer {peer_id:?} resolved an invalid secret from {source_desc}: {source}")]
    InvalidSecret {
        peer_id: String,
        source_desc: String,
        #[source]
        source: DomainError,
    },
    #[error("federation peer {peer_id:?} has invalid `via` reference {via:?}: {reason}")]
    InvalidVia {
        peer_id: String,
        via: String,
        reason: String,
    },
    #[error("federation `default_relay` {relay:?} is invalid: {reason}")]
    InvalidDefaultRelay { relay: String, reason: String },
    #[error("federation peer {peer_id:?} has invalid `relay_for_nodes`: {reason}")]
    InvalidRelayForNodes { peer_id: String, reason: String },
    #[error("invalid federation setting `{field}` ({value}): {reason}")]
    InvalidSetting {
        field: &'static str,
        value: String,
        reason: String,
    },
}

/// Pure startup resolution helper for `node` and `federation` using injectable environment and
/// file readers so unit tests run without process environment or filesystem mutation.
///
/// Returns `Ok(None)` immediately when `federation.mode == FederationMode::Disabled` without
/// touching environment variables or secret files.
///
/// # Errors
///
/// Returns a [`FederationResolutionError`] when `federation.mode != disabled` and local node
/// identity, numeric bounds, peer URLs, relay references, or peer secret sources fail validation
/// or resolution.
pub fn resolve_federation_config_with<EnvFn, FileFn>(
    node: &NodeConfig,
    federation: &FederationConfig,
    home_dir: Option<&Path>,
    read_env: EnvFn,
    read_file: FileFn,
) -> Result<Option<ResolvedFederationConfig>, FederationResolutionError>
where
    EnvFn: Fn(&str) -> Option<String>,
    FileFn: Fn(&Path) -> Result<String, std::io::Error>,
{
    match federation.mode {
        FederationMode::Disabled => return Ok(None),
        FederationMode::Peer | FederationMode::Relay => {}
    }

    if let Err((field, value, reason)) = validate_federation_settings(federation) {
        return Err(FederationResolutionError::InvalidSetting {
            field,
            value,
            reason,
        });
    }

    let raw_local_node =
        node.id
            .as_deref()
            .ok_or(FederationResolutionError::MissingLocalNodeId {
                mode: federation.mode,
            })?;
    let local_node = NodeId::parse(raw_local_node).map_err(|err| {
        FederationResolutionError::InvalidLocalNodeId {
            node_id: raw_local_node.to_owned(),
            reason: err.to_string(),
        }
    })?;

    let peers = federation
        .peers
        .iter()
        .map(|(raw_peer_id, entry)| {
            let resolved = resolve_peer(
                raw_peer_id,
                entry,
                &local_node,
                federation,
                home_dir,
                &read_env,
                &read_file,
            )?;
            Ok((resolved.node_id.clone(), resolved))
        })
        .collect::<Result<BTreeMap<NodeId, ResolvedFederationPeer>, FederationResolutionError>>()?;

    let default_relay = federation
        .default_relay
        .as_deref()
        .map(|relay_alias| {
            validate_federation_relay_alias(federation, Some(&local_node), None, relay_alias)
                .map_err(|reason| FederationResolutionError::InvalidDefaultRelay {
                    relay: relay_alias.to_owned(),
                    reason,
                })
        })
        .transpose()?;

    Ok(Some(ResolvedFederationConfig {
        local_node,
        mode: federation.mode,
        peers,
        default_relay,
        max_concurrent_peers: federation.max_concurrent_peers,
        request_timeout_ms: federation.request_timeout_ms,
        initial_backoff_ms: federation.initial_backoff_ms,
        max_backoff_ms: federation.max_backoff_ms,
        relay_pull_interval_seconds: federation.relay_pull_interval_seconds,
    }))
}

/// Resolves configured `node` and `federation` settings from the live process environment and
/// filesystem at broker startup.
///
/// Returns `Ok(None)` immediately when `federation.mode == FederationMode::Disabled`.
///
/// # Errors
///
/// See [`resolve_federation_config_with`].
pub fn resolve_federation_config(
    node: &NodeConfig,
    federation: &FederationConfig,
    home_dir: Option<&Path>,
) -> Result<Option<ResolvedFederationConfig>, FederationResolutionError> {
    resolve_federation_config_with(
        node,
        federation,
        home_dir,
        |var| std::env::var(var).ok(),
        |path| std::fs::read_to_string(path),
    )
}

fn resolve_peer<EnvFn, FileFn>(
    raw_peer_id: &str,
    entry: &FederationPeerConfig,
    local_node: &NodeId,
    federation: &FederationConfig,
    home_dir: Option<&Path>,
    read_env: &EnvFn,
    read_file: &FileFn,
) -> Result<ResolvedFederationPeer, FederationResolutionError>
where
    EnvFn: Fn(&str) -> Option<String>,
    FileFn: Fn(&Path) -> Result<String, std::io::Error>,
{
    let node_id =
        NodeId::parse(raw_peer_id).map_err(|err| FederationResolutionError::InvalidPeerNodeId {
            peer_id: raw_peer_id.to_owned(),
            reason: err.to_string(),
        })?;
    if &node_id == local_node {
        return Err(FederationResolutionError::SelfPeer {
            peer_id: raw_peer_id.to_owned(),
        });
    }

    let url =
        parse_peer_url(&entry.url).map_err(|err| FederationResolutionError::InvalidPeerUrl {
            peer_id: raw_peer_id.to_owned(),
            url: err.safe_value(),
            reason: err.reason(),
        })?;

    if !entry.trusted_relay && !entry.relay_for_nodes.is_empty() {
        return Err(FederationResolutionError::InvalidRelayForNodes {
            peer_id: raw_peer_id.to_owned(),
            reason: "relay_for_nodes is only allowed when trusted_relay is true".to_owned(),
        });
    }

    let relay_for_nodes = entry
        .relay_for_nodes
        .iter()
        .map(|raw_origin| {
            NodeId::parse(raw_origin).map_err(|err| {
                FederationResolutionError::InvalidRelayForNodes {
                    peer_id: raw_peer_id.to_owned(),
                    reason: format!("invalid origin node_id {raw_origin:?}: {err}"),
                }
            })
        })
        .collect::<Result<BTreeSet<NodeId>, FederationResolutionError>>()?;

    let via = entry
        .via
        .as_deref()
        .map(|via_alias| {
            validate_federation_relay_alias(
                federation,
                Some(local_node),
                Some(raw_peer_id),
                via_alias,
            )
            .map_err(|reason| FederationResolutionError::InvalidVia {
                peer_id: raw_peer_id.to_owned(),
                via: via_alias.to_owned(),
                reason,
            })
        })
        .transpose()?;

    let secret = resolve_peer_secret(raw_peer_id, entry, home_dir, read_env, read_file)?;

    Ok(ResolvedFederationPeer {
        node_id,
        url,
        secret,
        secret_env: entry.secret_env.clone(),
        via,
        trusted_relay: entry.trusted_relay,
        relay_for_nodes,
    })
}

fn resolve_peer_secret<EnvFn, FileFn>(
    raw_peer_id: &str,
    entry: &FederationPeerConfig,
    home_dir: Option<&Path>,
    read_env: &EnvFn,
    read_file: &FileFn,
) -> Result<SessionSecret, FederationResolutionError>
where
    EnvFn: Fn(&str) -> Option<String>,
    FileFn: Fn(&Path) -> Result<String, std::io::Error>,
{
    let source =
        entry
            .secret_source()
            .map_err(|err| FederationResolutionError::InvalidSecretSource {
                peer_id: raw_peer_id.to_owned(),
                reason: err.to_string(),
            })?;
    resolve_secret_with(&source, home_dir, read_env, read_file).map_err(|err| match err {
        SecretResolveError::MissingEnvVar { env_var } => FederationResolutionError::MissingEnvVar {
            peer_id: raw_peer_id.to_owned(),
            env_var,
        },
        SecretResolveError::FileIo { path, source } => FederationResolutionError::SecretFileIo {
            peer_id: raw_peer_id.to_owned(),
            path,
            source,
        },
        SecretResolveError::InvalidSecret {
            source_desc,
            source,
        } => FederationResolutionError::InvalidSecret {
            peer_id: raw_peer_id.to_owned(),
            source_desc,
            source,
        },
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::future::Future;
    use std::io;
    use std::pin::Pin;
    use std::sync::Arc;

    use tokio::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    use crate::broker::{
        BrokerOptions, BrokerService, ManualClock, ResolvedStaticIdentity, ResolvedWakeConfig,
        WakeExecutionOutcome, WakeExecutor, WakeRequest,
    };
    use crate::config::load_shipped_defaults;
    use crate::core::{RegisterMode, SessionId};
    use crate::protocol::mcp::{RegisterParams, SendMessageParams};
    use crate::storage::InMemoryStore;

    use super::*;

    #[derive(Debug, Clone, Default)]
    struct CapturingWakeExecutor {
        calls: Arc<Mutex<Vec<WakeRequest>>>,
    }

    impl WakeExecutor for CapturingWakeExecutor {
        fn execute(
            &self,
            request: WakeRequest,
            _cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = WakeExecutionOutcome> + Send>> {
            let calls = Arc::clone(&self.calls);
            Box::pin(async move {
                calls.lock().await.push(request);
                WakeExecutionOutcome::Exited { code: Some(0) }
            })
        }
    }

    fn env_reader(vars: BTreeMap<String, String>) -> impl Fn(&str) -> Option<String> {
        move |key| vars.get(key).cloned()
    }

    fn file_reader(
        files: BTreeMap<PathBuf, String>,
    ) -> impl Fn(&Path) -> Result<String, io::Error> {
        move |path| {
            files
                .get(path)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing test secret file"))
        }
    }

    fn sample_peer_config() -> (NodeConfig, FederationConfig) {
        let node = NodeConfig {
            id: Some("laptop-1".to_owned()),
        };
        let federation = FederationConfig {
            mode: FederationMode::Peer,
            peers: BTreeMap::from([
                (
                    "relay".to_owned(),
                    FederationPeerConfig {
                        url: "https://relay.example.internal:7337".to_owned(),
                        secret_env: Some("RELAY_PEER_SECRET".to_owned()),
                        secret_file: None,
                        via: None,
                        trusted_relay: true,
                        relay_for_nodes: vec!["laptop-2".to_owned()],
                    },
                ),
                (
                    "laptop-2".to_owned(),
                    FederationPeerConfig {
                        url: "http://10.99.0.12:7337".to_owned(),
                        secret_env: None,
                        secret_file: Some(PathBuf::from("~/.config/agentelegraph/laptop2.secret")),
                        via: Some("relay".to_owned()),
                        trusted_relay: false,
                        relay_for_nodes: Vec::new(),
                    },
                ),
            ]),
            default_relay: Some("relay".to_owned()),
            ..FederationConfig::default()
        };
        (node, federation)
    }

    #[test]
    fn disabled_mode_skips_secret_resolution_and_returns_none() {
        let node = NodeConfig { id: None };
        let federation = FederationConfig {
            mode: FederationMode::Disabled,
            peers: BTreeMap::from([(
                "laptop-2".to_owned(),
                FederationPeerConfig {
                    url: "http://10.99.0.12:7337".to_owned(),
                    secret_env: Some("MISSING_SECRET_SHOULD_NOT_BE_READ".to_owned()),
                    secret_file: None,
                    via: None,
                    trusted_relay: false,
                    relay_for_nodes: Vec::new(),
                },
            )]),
            ..FederationConfig::default()
        };

        let resolved = resolve_federation_config_with(
            &node,
            &federation,
            None,
            env_reader(BTreeMap::new()),
            file_reader(BTreeMap::new()),
        )
        .unwrap();
        assert_eq!(resolved, None);
    }

    #[test]
    fn resolves_peer_and_relay_configs_with_tilde_expansion_redaction_and_helpers() {
        let (node, federation) = sample_peer_config();
        let envs = BTreeMap::from([(
            "RELAY_PEER_SECRET".to_owned(),
            "  relay-top-secret-value\n".to_owned(),
        )]);
        let files = BTreeMap::from([(
            PathBuf::from("/home/tester/.config/agentelegraph/laptop2.secret"),
            "laptop2-file-secret-value\r\n".to_owned(),
        )]);

        let resolved = resolve_federation_config_with(
            &node,
            &federation,
            Some(Path::new("/home/tester")),
            env_reader(envs),
            file_reader(files),
        )
        .unwrap()
        .expect("enabled federation must resolve to Some");

        let laptop1 = NodeId::parse("laptop-1").unwrap();
        let laptop2 = NodeId::parse("laptop-2").unwrap();
        let relay = NodeId::parse("relay").unwrap();
        let laptop3 = NodeId::parse("laptop-3").unwrap();

        assert_eq!(resolved.local_node, laptop1);
        assert_eq!(resolved.mode, FederationMode::Peer);
        assert!(!resolved.is_relay());
        assert_eq!(resolved.default_relay.as_ref(), Some(&relay));
        assert_eq!(resolved.request_timeout(), Duration::from_millis(10_000));
        assert_eq!(resolved.initial_backoff(), Duration::from_millis(500));
        assert_eq!(resolved.max_backoff(), Duration::from_millis(30_000));
        assert_eq!(resolved.relay_pull_interval(), Duration::from_secs(30));

        let relay_peer = resolved.peer(&relay).unwrap();
        assert_eq!(
            relay_peer.url.as_str(),
            "https://relay.example.internal:7337/"
        );
        assert_eq!(relay_peer.secret_env.as_deref(), Some("RELAY_PEER_SECRET"));
        assert!(
            relay_peer
                .authenticates_secret(&SessionSecret::parse("relay-top-secret-value").unwrap())
        );
        assert!(!relay_peer.authenticates_secret(&SessionSecret::parse("wrong").unwrap()));
        assert!(relay_peer.allows_relay_origin(&laptop2));
        assert!(!relay_peer.allows_relay_origin(&laptop3));
        assert_eq!(resolved.fallback_relay_for(&laptop1), None);
        assert_eq!(resolved.fallback_relay_for(&relay), None);

        let laptop2_peer = resolved.peer(&laptop2).unwrap();
        assert_eq!(laptop2_peer.url.as_str(), "http://10.99.0.12:7337/");
        assert_eq!(laptop2_peer.secret_env, None);
        assert_eq!(laptop2_peer.via.as_ref(), Some(&relay));
        assert!(!laptop2_peer.trusted_relay);
        assert!(!laptop2_peer.allows_relay_origin(&laptop1));
        assert_eq!(resolved.fallback_relay_for(&laptop2), Some(&relay));
        assert_eq!(resolved.fallback_relay_for(&laptop3), Some(&relay));

        // Debug output must never leak resolved secret values.
        let debug_dump = format!("{resolved:?}");
        assert!(!debug_dump.contains("relay-top-secret-value"));
        assert!(!debug_dump.contains("laptop2-file-secret-value"));
        assert!(debug_dump.contains("SessionSecret(<redacted>)"));

        // Wiring through BrokerOptions into BrokerService exposes the resolved config.
        let defaults = load_shipped_defaults().unwrap().config;
        let default_broker = BrokerService::with_options(
            Box::new(InMemoryStore::new()),
            BrokerOptions::new(defaults.sessions.clone(), defaults.display.clone()),
        );
        assert!(default_broker.federation().is_none());
        assert!(default_broker.local_node().is_none());

        let federated_broker = BrokerService::with_options(
            Box::new(InMemoryStore::new()),
            BrokerOptions::new(defaults.sessions, defaults.display)
                .with_federation(resolved.clone()),
        );
        assert_eq!(federated_broker.federation(), Some(&resolved));
        assert_eq!(federated_broker.local_node(), Some(&laptop1));

        // Relay mode resolves cleanly with `is_relay() == true`.
        let relay_resolved = resolve_federation_config_with(
            &NodeConfig {
                id: Some("relay-01".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Relay,
                peers: BTreeMap::from([(
                    "laptop-1".to_owned(),
                    FederationPeerConfig {
                        url: "http://10.99.0.11:7337".to_owned(),
                        secret_env: Some("LAPTOP1_SECRET".to_owned()),
                        secret_file: None,
                        via: None,
                        trusted_relay: false,
                        relay_for_nodes: Vec::new(),
                    },
                )]),
                ..FederationConfig::default()
            },
            None,
            env_reader(BTreeMap::from([(
                "LAPTOP1_SECRET".to_owned(),
                "laptop1-shared-secret".to_owned(),
            )])),
            file_reader(BTreeMap::new()),
        )
        .unwrap()
        .expect("relay mode must resolve to Some");
        assert!(relay_resolved.is_relay());
        assert_eq!(relay_resolved.default_relay, None);
        assert_eq!(relay_resolved.peers.len(), 1);
    }

    #[tokio::test]
    async fn wake_dispatcher_scrubs_federation_peer_secret_env_vars() {
        let (node, federation) = sample_peer_config();
        let resolved = resolve_federation_config_with(
            &node,
            &federation,
            Some(Path::new("/home/tester")),
            env_reader(BTreeMap::from([(
                "RELAY_PEER_SECRET".to_owned(),
                "relay-top-secret".to_owned(),
            )])),
            file_reader(BTreeMap::from([(
                PathBuf::from("/home/tester/.config/agentelegraph/laptop2.secret"),
                "laptop2-secret".to_owned(),
            )])),
        )
        .unwrap()
        .unwrap();

        let defaults = load_shipped_defaults().unwrap().config;
        let clock = Arc::new(ManualClock::from_millis(10_000).unwrap());
        let executor = Arc::new(CapturingWakeExecutor::default());
        let bot_id = SessionId::parse("bot").unwrap();
        let bot_secret = SessionSecret::parse("bot-secret").unwrap();
        let static_identities = BTreeMap::from([(
            bot_id,
            ResolvedStaticIdentity {
                secret: bot_secret,
                secret_env: Some("BOT_SECRET".to_owned()),
                allow_takeover: true,
                description: None,
                roles: BTreeSet::new(),
                wake: Some(ResolvedWakeConfig {
                    command: vec!["echo".to_owned(), "wake".to_owned()],
                    cooldown_seconds: 30,
                    timeout_seconds: 60,
                    working_dir: None,
                }),
            },
        )]);

        let broker = BrokerService::with_options(
            Box::new(InMemoryStore::new()),
            BrokerOptions::new(defaults.sessions, defaults.display)
                .with_clock(clock)
                .with_timing_dir(None)
                .with_static_identities(static_identities)
                .with_federation(resolved)
                .with_wake_executor(executor.clone()),
        );

        let sender = broker
            .register(
                RegisterParams {
                    session_id: Some("sender".to_owned()),
                    vendor: "codex".to_owned(),
                    workspace: "/repo".to_owned(),
                    mode: Some(RegisterMode::SendOnly),
                    ..RegisterParams::default()
                },
                None,
                None,
            )
            .await
            .unwrap()
            .data;

        broker
            .send_message(
                SendMessageParams {
                    from_session: Some("sender".to_owned()),
                    session_secret: Some(sender.session_secret),
                    to_session: Some("bot".to_owned()),
                    body: "wake up".to_owned(),
                    ..SendMessageParams::default()
                },
                None,
            )
            .await
            .unwrap();
        broker.drain_wake_tasks().await;

        let calls = executor.calls.lock().await;
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0]
                .scrub_env_vars
                .iter()
                .any(|var| var == "RELAY_PEER_SECRET"),
            "expected RELAY_PEER_SECRET to be scrubbed from wake subprocesses: {:?}",
            calls[0].scrub_env_vars
        );
    }

    #[test]
    fn rejects_missing_invalid_and_leaky_secrets_and_url_credentials_without_leaking() {
        let (node, federation) = sample_peer_config();
        let empty_env = env_reader(BTreeMap::new());
        let empty_files = file_reader(BTreeMap::new());

        // Missing env var (provide laptop-2's secret file so BTreeMap iteration reaches `relay`).
        let laptop2_files = BTreeMap::from([(
            PathBuf::from("/home/tester/.config/agentelegraph/laptop2.secret"),
            "laptop2-secret\n".to_owned(),
        )]);
        let missing_env = resolve_federation_config_with(
            &node,
            &federation,
            Some(Path::new("/home/tester")),
            &empty_env,
            file_reader(laptop2_files),
        )
        .unwrap_err();
        assert!(matches!(
            missing_env,
            FederationResolutionError::MissingEnvVar { ref peer_id, ref env_var }
                if peer_id == "relay" && env_var == "RELAY_PEER_SECRET"
        ));

        // Missing secret file.
        let envs = BTreeMap::from([("RELAY_PEER_SECRET".to_owned(), "relay-secret".to_owned())]);
        let missing_file = resolve_federation_config_with(
            &node,
            &federation,
            Some(Path::new("/home/tester")),
            env_reader(envs.clone()),
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            missing_file,
            FederationResolutionError::SecretFileIo { ref peer_id, ref path, .. }
                if peer_id == "laptop-2"
                    && path == Path::new("/home/tester/.config/agentelegraph/laptop2.secret")
        ));

        // Invalid secret with control character must not leak secret bytes in Display or Debug.
        let leaky_files = BTreeMap::from([(
            PathBuf::from("/home/tester/.config/agentelegraph/laptop2.secret"),
            "supersecret-prefix\x07supersecret-suffix".to_owned(),
        )]);
        let bad_secret = resolve_federation_config_with(
            &node,
            &federation,
            Some(Path::new("/home/tester")),
            env_reader(envs),
            file_reader(leaky_files),
        )
        .unwrap_err();
        assert!(matches!(
            bad_secret,
            FederationResolutionError::InvalidSecret { ref peer_id, .. } if peer_id == "laptop-2"
        ));
        let display_err = bad_secret.to_string();
        let debug_err = format!("{bad_secret:?}");
        for text in [&display_err, &debug_err] {
            assert!(!text.contains("supersecret-prefix"));
            assert!(!text.contains("supersecret-suffix"));
        }

        // Embedded URL credentials must be rejected and redacted across EVERY error path
        // (direct embedded credentials, wrong scheme, whitespace/NUL, parse failure, triple-slash,
        // missing `://`, and passwords containing `@`).
        for cred_url in [
            "https://alice:hunter2-password@laptop-2.example:7337",
            "ftp://alice:hunter2-password@laptop-2.example:7337",
            " https://alice:hunter2-password@laptop-2.example:7337 ",
            "https://alice:hunter2-password@laptop-2.example:99999",
            "https://alice:hunter2-password@",
            "http:///alice:hunter2-password@laptop-2.example:7337",
            "http:alice:hunter2-password@laptop-2.example:7337",
            "https://alice:p@ss-hunter2-password@laptop-2.example:99999/path",
            "https://alice:hunter2-password\0tail@laptop-2.example:7337",
        ] {
            let cred_fed = FederationConfig {
                mode: FederationMode::Relay,
                peers: BTreeMap::from([(
                    "laptop-2".to_owned(),
                    FederationPeerConfig {
                        url: cred_url.to_owned(),
                        secret_env: Some("LAPTOP2_SECRET".to_owned()),
                        secret_file: None,
                        via: None,
                        trusted_relay: false,
                        relay_for_nodes: Vec::new(),
                    },
                )]),
                ..FederationConfig::default()
            };
            let cred_err =
                resolve_federation_config_with(&node, &cred_fed, None, &empty_env, &empty_files)
                    .unwrap_err();
            assert!(
                matches!(
                    cred_err,
                    FederationResolutionError::InvalidPeerUrl { ref peer_id, .. }
                        if peer_id == "laptop-2"
                ),
                "expected InvalidPeerUrl for {cred_url:?}, got {cred_err:?}"
            );
            for text in [cred_err.to_string(), format!("{cred_err:?}")] {
                assert!(
                    !text.contains("hunter2-password"),
                    "leaked password for {cred_url:?}: {text}"
                );
                assert!(
                    !text.contains("alice:"),
                    "leaked username for {cred_url:?}: {text}"
                );
            }
        }
    }

    #[test]
    fn rejects_invalid_direct_federation_resolution_invariants() {
        let empty_env = env_reader(BTreeMap::new());
        let empty_files = file_reader(BTreeMap::new());

        // Missing node.id in enabled mode.
        let missing_node = resolve_federation_config_with(
            &NodeConfig { id: None },
            &FederationConfig {
                mode: FederationMode::Peer,
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            missing_node,
            FederationResolutionError::MissingLocalNodeId {
                mode: FederationMode::Peer
            }
        ));

        // Self-peer rejected.
        let self_peer = resolve_federation_config_with(
            &NodeConfig {
                id: Some("laptop-1".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Peer,
                peers: BTreeMap::from([(
                    "laptop-1".to_owned(),
                    FederationPeerConfig {
                        url: "http://127.0.0.1:7337".to_owned(),
                        secret_env: Some("SELF_SECRET".to_owned()),
                        secret_file: None,
                        via: None,
                        trusted_relay: false,
                        relay_for_nodes: Vec::new(),
                    },
                )]),
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            self_peer,
            FederationResolutionError::SelfPeer { ref peer_id } if peer_id == "laptop-1"
        ));

        // Zero request_timeout_ms rejected.
        let zero_timeout = resolve_federation_config_with(
            &NodeConfig {
                id: Some("laptop-1".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Peer,
                request_timeout_ms: 0,
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            zero_timeout,
            FederationResolutionError::InvalidSetting {
                field: "request_timeout_ms",
                ..
            }
        ));

        // Invalid local node.id, invalid peer node_id, missing secret source, invalid via,
        // untrusted relay_for_nodes, and invalid default_relay are all rejected directly.
        let bad_local = resolve_federation_config_with(
            &NodeConfig {
                id: Some("Bad_Node".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Peer,
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            bad_local,
            FederationResolutionError::InvalidLocalNodeId { .. }
        ));

        let bad_peer_key = resolve_federation_config_with(
            &NodeConfig {
                id: Some("laptop-1".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Peer,
                peers: BTreeMap::from([(
                    "Bad_Peer".to_owned(),
                    FederationPeerConfig {
                        url: "http://10.0.0.2:7337".to_owned(),
                        secret_env: Some("S".to_owned()),
                        secret_file: None,
                        via: None,
                        trusted_relay: false,
                        relay_for_nodes: Vec::new(),
                    },
                )]),
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            bad_peer_key,
            FederationResolutionError::InvalidPeerNodeId { .. }
        ));

        let missing_source = resolve_federation_config_with(
            &NodeConfig {
                id: Some("laptop-1".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Peer,
                peers: BTreeMap::from([(
                    "laptop-2".to_owned(),
                    FederationPeerConfig {
                        url: "http://10.0.0.2:7337".to_owned(),
                        secret_env: None,
                        secret_file: None,
                        via: None,
                        trusted_relay: false,
                        relay_for_nodes: Vec::new(),
                    },
                )]),
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            missing_source,
            FederationResolutionError::InvalidSecretSource { .. }
        ));

        let bad_via = resolve_federation_config_with(
            &NodeConfig {
                id: Some("laptop-1".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Peer,
                peers: BTreeMap::from([(
                    "laptop-2".to_owned(),
                    FederationPeerConfig {
                        url: "http://10.0.0.2:7337".to_owned(),
                        secret_env: Some("S".to_owned()),
                        secret_file: None,
                        via: Some("missing-relay".to_owned()),
                        trusted_relay: false,
                        relay_for_nodes: Vec::new(),
                    },
                )]),
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            bad_via,
            FederationResolutionError::InvalidVia { .. }
        ));

        let bad_relay_for = resolve_federation_config_with(
            &NodeConfig {
                id: Some("laptop-1".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Peer,
                peers: BTreeMap::from([(
                    "laptop-2".to_owned(),
                    FederationPeerConfig {
                        url: "http://10.0.0.2:7337".to_owned(),
                        secret_env: Some("S".to_owned()),
                        secret_file: None,
                        via: None,
                        trusted_relay: false,
                        relay_for_nodes: vec!["laptop-3".to_owned()],
                    },
                )]),
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            bad_relay_for,
            FederationResolutionError::InvalidRelayForNodes { .. }
        ));

        let bad_default_relay = resolve_federation_config_with(
            &NodeConfig {
                id: Some("laptop-1".to_owned()),
            },
            &FederationConfig {
                mode: FederationMode::Peer,
                default_relay: Some("missing-relay".to_owned()),
                ..FederationConfig::default()
            },
            None,
            &empty_env,
            &empty_files,
        )
        .unwrap_err();
        assert!(matches!(
            bad_default_relay,
            FederationResolutionError::InvalidDefaultRelay { .. }
        ));
    }
}
