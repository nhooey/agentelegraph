//! Broker service coordinating durable storage, in-process waiter wakeups, and Claude channel push.

mod auth;
mod cancel;
pub mod hub;
mod register;
mod send;
mod service;
mod wait;

#[cfg(test)]
mod tests;

pub use auth::WaitAuthPlan;
pub use hub::{WaiterGuard, WakeupHub};
pub use service::{BrokerError, BrokerService, HealthMetrics};
pub use wait::WaitOutcome;
