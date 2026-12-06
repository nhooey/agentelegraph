//! Pure functional domain core for session registry, routing, and message delivery.
//!
//! Uses `std` alone with immutable values, algebraic data types, and deterministic collections.

pub mod display;
pub mod model;
pub mod state;

pub use display::{
    INBOUND_PREFIX, InboundDisplayCapability, InboundMessageDisplay, InboundMessageSummary,
    MarkdownDisplay, OUTBOUND_PREFIX, OutboundMessageSummary, PlainTextDisplay,
    REGISTRATION_PREFIX, SESSIONS_PREFIX, format_inbound_batch_plain,
    format_inbound_batch_plain_summaries, format_inbound_markdown, format_inbound_markdown_summary,
    format_inbound_plain, format_inbound_plain_summary, format_outbound_markdown,
    format_outbound_markdown_summary, format_registration_markdown, format_sessions_markdown,
    inbound_display_capability,
};
pub use model::{
    ClientVendor, DeliveryState, DomainError, MessageId, MessageRecord, PeerSummary, RegisterInput,
    SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};
pub use state::{BrokerState, DeliverOutcome, EnqueueOutcome, RegisterOutcome};
