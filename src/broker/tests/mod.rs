//! Focused broker unit tests split by concern.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod ack;
mod activity;
mod alerts;
mod auth;
mod clock;
mod history;
mod identities;
mod policy;
mod query;
mod register;
mod send;
mod wait;
mod wake;

use std::collections::BTreeMap;

use crate::config::{SessionsConfig, load_shipped_defaults};
use crate::core::DisplayFormat;
use crate::storage::InMemoryStore;

use super::BrokerService;

pub(super) fn shipped_display_format() -> DisplayFormat {
    load_shipped_defaults().unwrap().config.display
}

pub(super) fn bound(session_id: &crate::core::SessionId) -> (crate::core::SessionId, u64) {
    (session_id.clone(), crate::core::DEFAULT_SESSION_EPOCH)
}

pub(super) fn test_broker() -> BrokerService {
    BrokerService::new(
        Box::new(InMemoryStore::new()),
        SessionsConfig {
            ttl_seconds: 3600,
            max_wait_seconds: 0,
            identities: BTreeMap::new(),
        },
        shipped_display_format(),
    )
}
