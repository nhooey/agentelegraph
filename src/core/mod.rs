//! Pure functional domain core for session registry, routing, and message delivery.
//!
//! Uses immutable values, algebraic data types, and deterministic collections.

pub mod display;
pub mod harness;
pub mod model;
pub mod state;

pub use display::{
    DisplayFormat, InboundDisplayCapability, InboundMessageSummary, PreviewMode, RenderTarget,
    SessionRow, detect_render_target, format_inbound_batch_plain_summaries_with_style,
    format_inbound_batch_plain_with_style, format_inbound_plain_summary_with_style,
    format_inbound_plain_with_style, format_message_with_style,
    format_message_with_style_and_width, format_recipient_warning, format_registration_with_style,
    format_relative_age, format_revoke_with_style, format_sessions_with_style,
    format_utc_timestamp, inbound_display_capability, parse_columns_env, render_example_exchange,
    render_example_exchange_with_width,
};
pub use harness::{AGENT_CONTEXT_ENV_VARS, Harness};
pub use model::{
    ClientVendor, DeliveryState, DomainError, MessageBody, MessageId, MessageRecord, PeerSummary,
    RecipientStatus, RegisterInput, RegisterMode, SendMessageInput, SessionId, SessionRecord,
    SessionSecret, TimestampMs, Workspace, authorize_registration, normalize_optional_text,
};
pub use state::{BrokerState, DeliverOutcome, EnqueueOutcome, RegisterOutcome, RevokeOutcome};
