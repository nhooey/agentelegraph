//! Broker-facing CLI subcommands (`query`, `unread`, `activity`, `send`, `wait`, `revoke`, `ack`, `messages`, `status`, `cancel-waiter`).

pub(super) mod ack;
pub(super) mod activity;
pub(super) mod cancel_waiter;
pub(super) mod credentials;
pub(super) mod messages;
pub(super) mod query;
pub(super) mod revoke;
pub(super) mod send;
pub(super) mod status;
pub(super) mod wait;
