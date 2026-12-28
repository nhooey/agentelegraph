//! Consolidated configuration options for constructing a [`super::BrokerService`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::config::{MessagesConfig, PolicyConfig, SessionsConfig};
use crate::core::{DisplayFormat, SessionId};
use crate::hooks::timing::default_register_timing_dir;

use super::clock::{Clock, SystemClock};
use super::federation_config::ResolvedFederationConfig;
use super::identities::ResolvedStaticIdentity;
use super::wake::{WakeEndpoint, WakeExecutor};

/// Configuration options controlling [`super::BrokerService`] behavior.
#[derive(Clone, Debug)]
pub struct BrokerOptions {
    pub sessions_config: SessionsConfig,
    pub messages_config: MessagesConfig,
    pub display: DisplayFormat,
    pub clock: Arc<dyn Clock>,
    pub timing_dir: Option<PathBuf>,
    pub antigravity_user_markdown_safe: bool,
    pub static_identities: BTreeMap<SessionId, ResolvedStaticIdentity>,
    pub policy: PolicyConfig,
    pub federation: Option<ResolvedFederationConfig>,
    pub wake_executor: Option<Arc<dyn WakeExecutor>>,
    pub wake_endpoint: Option<WakeEndpoint>,
    pub shutdown_token: Option<CancellationToken>,
}

impl BrokerOptions {
    /// Builds broker options with production defaults (`SystemClock`, default timing directory,
    /// `antigravity_user_markdown_safe = true`, no pre-provisioned static identities, default
    /// message ack-lease settings, and open messaging policy).
    #[must_use]
    pub fn new(sessions_config: SessionsConfig, display: DisplayFormat) -> Self {
        Self {
            sessions_config,
            messages_config: MessagesConfig::default(),
            display,
            clock: Arc::new(SystemClock),
            timing_dir: default_register_timing_dir(),
            antigravity_user_markdown_safe: true,
            static_identities: BTreeMap::new(),
            policy: PolicyConfig::default(),
            federation: None,
            wake_executor: None,
            wake_endpoint: None,
            shutdown_token: None,
        }
    }

    /// Overrides the [`Clock`] used to read timestamps across broker operations.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Overrides the directory used to look up and consume prompt-submit registration timestamps.
    #[must_use]
    pub fn with_timing_dir(mut self, timing_dir: Option<PathBuf>) -> Self {
        self.timing_dir = timing_dir;
        self
    }

    /// Overrides whether the local Antigravity CLI supports inline `metadata.user_markdown`.
    #[must_use]
    pub const fn with_antigravity_user_markdown_safe(mut self, safe: bool) -> Self {
        self.antigravity_user_markdown_safe = safe;
        self
    }

    /// Overrides the [`SessionsConfig`] liveness and wait limits.
    #[must_use]
    pub fn with_sessions_config(mut self, sessions_config: SessionsConfig) -> Self {
        self.sessions_config = sessions_config;
        self
    }

    /// Overrides the [`MessagesConfig`] acknowledgment lease and redelivery settings.
    #[must_use]
    pub const fn with_messages_config(mut self, messages_config: MessagesConfig) -> Self {
        self.messages_config = messages_config;
        self
    }

    /// Overrides the [`DisplayFormat`] rendering settings.
    #[must_use]
    pub fn with_display(mut self, display: DisplayFormat) -> Self {
        self.display = display;
        self
    }

    /// Configures resolved permanent bot identities enforced during `register`.
    #[must_use]
    pub fn with_static_identities(
        mut self,
        static_identities: BTreeMap<SessionId, ResolvedStaticIdentity>,
    ) -> Self {
        self.static_identities = static_identities;
        self
    }

    /// Configures the messaging ACL and `to_filter` broadcast policy enforced during `send_message`.
    #[must_use]
    pub fn with_policy(mut self, policy: PolicyConfig) -> Self {
        self.policy = policy;
        self
    }

    /// Configures startup-resolved multi-machine federation settings (`None` by default keeps
    /// single-host mode untouched).
    #[must_use]
    pub fn with_federation(mut self, federation: ResolvedFederationConfig) -> Self {
        self.federation = Some(federation);
        self
    }

    /// Overrides the [`WakeExecutor`] used to run per-identity `wake_command` invocations.
    #[must_use]
    pub fn with_wake_executor(mut self, executor: Arc<dyn WakeExecutor>) -> Self {
        self.wake_executor = Some(executor);
        self
    }

    /// Configures the broker listen host and port exported to woken subprocesses via
    /// `AGENTELEGRAPH_HOST` and `AGENTELEGRAPH_PORT`.
    #[must_use]
    pub fn with_wake_endpoint(mut self, endpoint: WakeEndpoint) -> Self {
        self.wake_endpoint = Some(endpoint);
        self
    }

    /// Overrides the shared [`CancellationToken`] signalled during broker shutdown.
    #[must_use]
    pub fn with_shutdown_token(mut self, shutdown_token: CancellationToken) -> Self {
        self.shutdown_token = Some(shutdown_token);
        self
    }
}
