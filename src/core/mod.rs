//! Pure functional domain core for session registry, routing, and message delivery.
//!
//! Uses `std` alone with immutable values, algebraic data types, and deterministic collections.

pub mod model;
pub mod state;

pub use model::{
    ClientVendor, DeliveryState, DomainError, MessageId, MessageRecord, PeerSummary, RegisterInput,
    SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};
pub use state::{BrokerState, DeliverOutcome, EnqueueOutcome, RegisterOutcome};
