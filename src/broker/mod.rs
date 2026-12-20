//! Broker service coordinating durable storage, in-process waiter wakeups, and Claude channel push.

mod ack;
mod alerts;
mod auth;
mod cancel;
mod clock;
pub mod hub;
mod identities;
mod options;
mod query;
mod register;
mod send;
mod service;
mod wait;

#[cfg(test)]
mod tests;

pub use alerts::{AlertSuppressionReason, DEFAULT_UNREAD_ALERT_BATCH_LIMIT};
pub use auth::WaitAuthPlan;
pub use clock::{Clock, ManualClock, SystemClock};
pub use hub::{WaiterGuard, WakeupHub};
pub use identities::{
    ResolvedStaticIdentity, StaticIdentityResolutionError, resolve_static_identities,
    resolve_static_identities_with,
};
pub use options::BrokerOptions;
pub use service::{BrokerError, BrokerService, HealthMetrics};
pub use wait::WaitOutcome;
