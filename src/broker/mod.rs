//! Broker service coordinating durable storage, in-process waiter wakeups, and Claude channel push.

mod ack;
mod alerts;
mod auth;
mod cancel;
mod clock;
mod federation;
mod federation_config;
mod federation_worker;
pub mod hub;
mod identities;
mod options;
mod query;
mod register;
mod send;
mod service;
mod wait;
pub mod wake;

#[cfg(test)]
mod tests;

pub use alerts::{AlertSuppressionReason, DEFAULT_UNREAD_ALERT_BATCH_LIMIT};
pub use auth::WaitAuthPlan;
pub use clock::{Clock, ManualClock, SystemClock};
pub use federation::{FederationIngestError, FederationIngestOutcome};
pub use federation_config::{
    FederationResolutionError, ResolvedFederationConfig, ResolvedFederationPeer,
    resolve_federation_config, resolve_federation_config_with,
};
pub use federation_worker::{
    DEFAULT_OUTBOX_DISCOVERY_LIMIT, FederationForwarder, MAX_ENTRIES_PER_PEER_SWEEP,
    MAX_RELAY_PULL_PAGES_PER_SWEEP,
};
pub use hub::{DeliveryGuard, WaiterGuard, WakeupHub};
pub use identities::{
    ResolvedStaticIdentity, StaticIdentityResolutionError, resolve_static_identities,
    resolve_static_identities_with,
};
pub use options::BrokerOptions;
pub use query::validate_message_body_scope;
pub use send::SEND_HANDOFF_TIMEOUT;
pub use service::{BrokerError, BrokerService, HealthMetrics};
pub use wait::WaitOutcome;
pub use wake::{
    ENV_WAKE_FROM_SESSION, ENV_WAKE_HOST, ENV_WAKE_MESSAGE_ID, ENV_WAKE_PORT, ENV_WAKE_SESSION_ID,
    ENV_WAKE_THREAD_ID, IdentityWakeState, MAX_WAKE_THREAD_ID_BYTES, PendingWake,
    ProcessWakeExecutor, ResolvedWakeConfig, WakeDecision, WakeDispatchStatus, WakeDispatcher,
    WakeEndpoint, WakeExecutionOutcome, WakeExecutor, WakeReadinessProbe, WakeRequest,
    WakeSkipReason, cooldown_remaining, evaluate_wake_eligibility, is_synthetic_broker_message,
    sanitize_wake_env_thread_id, sibling_secret_env_vars,
};
