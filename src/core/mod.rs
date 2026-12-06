//! Pure functional domain core for session registry, routing, and message delivery.
//!
//! Uses `std` alone with immutable values, algebraic data types, and deterministic collections.

pub mod display;
pub mod harness;
pub mod model;
pub mod state;

pub use display::{
    DisplayFormat, INBOUND_PREFIX, InboundDisplayCapability, InboundMessageDisplay,
    InboundMessageSummary, MarkdownDisplay, OUTBOUND_PREFIX, OutboundMessageSummary,
    PlainTextDisplay, PreviewMode, REGISTRATION_PREFIX, RenderTarget, SESSIONS_PREFIX,
    detect_render_target, format_inbound_batch_plain, format_inbound_batch_plain_summaries,
    format_inbound_batch_plain_summaries_with_style, format_inbound_batch_plain_with_style,
    format_inbound_markdown, format_inbound_markdown_summary, format_inbound_plain,
    format_inbound_plain_summary, format_inbound_plain_summary_with_style,
    format_inbound_plain_with_style, format_message_with_style, format_outbound_markdown,
    format_outbound_markdown_summary, format_registration_markdown, format_registration_with_style,
    format_sessions_markdown, format_sessions_with_style, inbound_display_capability,
    render_example_exchange,
};
pub use harness::{AGENT_CONTEXT_ENV_VARS, Harness};
pub use model::{
    ClientVendor, DeliveryState, DomainError, MessageId, MessageRecord, PeerSummary, RegisterInput,
    RegisterMode, SendMessageInput, SessionId, SessionRecord, SessionSecret, TimestampMs,
};
pub use state::{BrokerState, DeliverOutcome, EnqueueOutcome, RegisterOutcome};
