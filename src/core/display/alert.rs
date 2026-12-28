//! Pure intermediate representation (IR) builder and compact formatter for delayed
//! unread-timeout alert notifications.

use std::collections::BTreeMap;

use crate::core::model::{
    ALERT_META_ACK_STATE_KEY, ALERT_META_DELIVERY_STATE_KEY, ALERT_META_ORIGINAL_MESSAGE_ID_KEY,
    ALERT_META_ORIGINAL_TO_SESSION_KEY, ALERT_META_RECIPIENT_STATUS_KEY,
    ALERT_META_WAITED_SECONDS_KEY, AckState, AckTimeoutAlertMeta, DeliveryState, MessageId,
    MessageRecord, PeerAddress, RecipientStatus, SessionId, UnreadTimeoutAlertMeta,
    is_ack_timeout_alert_metadata,
};

use super::card::{CardRenderContext, render_card, thread_badge};
use super::format::{DisplayFormat, RenderTarget, format_duration_seconds, normalized_body_lines};
use super::ir::{BadgeStyle, DisplayBadge, DisplayCard};

fn format_unread_alert_suffix(
    delivery_state: DeliveryState,
    recipient_status: Option<RecipientStatus>,
    to_session: Option<&SessionId>,
) -> String {
    let remote_node = to_session
        .and_then(|session| PeerAddress::parse(session.as_str()).ok())
        .and_then(|addr| addr.node().cloned());
    match (delivery_state, recipient_status) {
        (DeliveryState::QueuedForPeer, _) => match remote_node {
            Some(node) => {
                format!("(still queued_for_peer; peer {node} unreachable or buffered)")
            }
            None => "(still queued_for_peer)".to_owned(),
        },
        (DeliveryState::Pending, Some(status)) => {
            format!("(still pending, {})", status.as_str())
        }
        (DeliveryState::Pending, None) => match remote_node {
            Some(node) => format!("(still pending on peer {node})"),
            None => "(still pending)".to_owned(),
        },
        (state @ (DeliveryState::Delivered | DeliveryState::Revoked), Some(status)) => {
            format!("(still {}, {})", state.as_str(), status.as_str())
        }
        (state @ (DeliveryState::Delivered | DeliveryState::Revoked), None) => {
            format!("(still {})", state.as_str())
        }
    }
}

fn build_structured_unread_alert_card(
    meta: &UnreadTimeoutAlertMeta,
    thread_id: Option<&str>,
    body: &str,
    fmt: &DisplayFormat,
) -> DisplayCard {
    let waited = format_duration_seconds(meta.waited_seconds);
    let prefix = format!("{} Unread after {waited}:", fmt.unread_alert_prefix);
    let badges = [
        Some(DisplayBadge {
            emoji: fmt.session_emoji.clone(),
            value: meta.original_to_session.as_str().to_owned(),
            style: BadgeStyle::Code,
        }),
        thread_badge(thread_id, fmt),
        Some(DisplayBadge {
            emoji: fmt.sequence_emoji.clone(),
            value: meta.original_message_id.to_string(),
            style: BadgeStyle::Code,
        }),
    ]
    .into_iter()
    .flatten()
    .collect();

    // Broker-generated synthetic alerts carry a single-line fallback summary repeating the
    // structured header fields; keep structured banners single-line unless explicit multiline
    // detail text is present, in which case newlines are preserved verbatim.
    let raw_lines = normalized_body_lines(body);
    let body_lines = if raw_lines.len() > 1 {
        raw_lines.into_iter().map(ToOwned::to_owned).collect()
    } else {
        Vec::new()
    };

    DisplayCard {
        prefix,
        badges,
        suffix: Some(format_unread_alert_suffix(
            meta.delivery_state,
            meta.recipient_status,
            Some(&meta.original_to_session),
        )),
        recipients: None,
        body_lines,
        warnings: Vec::new(),
        underline_when_empty: false,
    }
}

fn build_fallback_unread_alert_card(
    message_id: i64,
    thread_id: Option<&str>,
    body: &str,
    metadata: &BTreeMap<String, String>,
    fmt: &DisplayFormat,
) -> DisplayCard {
    let prefix = metadata
        .get(ALERT_META_WAITED_SECONDS_KEY)
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or_else(
            || fmt.unread_alert_prefix.clone(),
            |secs| {
                format!(
                    "{} Unread after {}:",
                    fmt.unread_alert_prefix,
                    format_duration_seconds(secs)
                )
            },
        );

    let original_to_session = metadata
        .get(ALERT_META_ORIGINAL_TO_SESSION_KEY)
        .and_then(|raw| SessionId::parse(raw).ok());
    let session_badge = original_to_session.as_ref().map(|session| DisplayBadge {
        emoji: fmt.session_emoji.clone(),
        value: session.as_str().to_owned(),
        style: BadgeStyle::Code,
    });

    let seq_id = metadata
        .get(ALERT_META_ORIGINAL_MESSAGE_ID_KEY)
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .and_then(|id| MessageId::new(id).ok())
        .map_or(message_id, MessageId::as_i64);
    let seq_badge = DisplayBadge {
        emoji: fmt.sequence_emoji.clone(),
        value: seq_id.to_string(),
        style: BadgeStyle::Code,
    };

    let badges = [session_badge, thread_badge(thread_id, fmt), Some(seq_badge)]
        .into_iter()
        .flatten()
        .collect();

    let parsed_delivery_state = metadata
        .get(ALERT_META_DELIVERY_STATE_KEY)
        .and_then(|raw| DeliveryState::parse(raw).ok());
    let parsed_recipient_status = metadata
        .get(ALERT_META_RECIPIENT_STATUS_KEY)
        .and_then(|raw| RecipientStatus::parse(raw).ok());
    let suffix = match (parsed_delivery_state, parsed_recipient_status) {
        (Some(state), status) => Some(format_unread_alert_suffix(
            state,
            status,
            original_to_session.as_ref(),
        )),
        (None, Some(status)) => Some(format_unread_alert_suffix(
            DeliveryState::Pending,
            Some(status),
            original_to_session.as_ref(),
        )),
        (None, None) => None,
    };

    DisplayCard {
        prefix,
        badges,
        suffix,
        recipients: None,
        body_lines: normalized_body_lines(body)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
        warnings: Vec::new(),
        underline_when_empty: false,
    }
}

/// Builds a pure [`DisplayCard`] IR for a synthetic unread-timeout alert from raw message fields.
///
/// When structured [`UnreadTimeoutAlertMeta`] parses cleanly from `metadata`, produces a compact
/// alert card using `fmt.unread_alert_prefix` and formatted wait duration (for example
/// `⏳ ❯ Unread after 5m: 🤖·<to_session>  🔖·<id> (still pending, <recipient_status>)`).
/// When metadata is partial or legacy, gracefully falls back to available metadata badges and
/// preserves `body` newlines verbatim.
#[must_use]
pub fn build_unread_alert_card_parts(
    message_id: i64,
    thread_id: Option<&str>,
    body: &str,
    metadata: &BTreeMap<String, String>,
    fmt: &DisplayFormat,
) -> DisplayCard {
    if let Some(meta) = UnreadTimeoutAlertMeta::from_metadata(metadata) {
        return build_structured_unread_alert_card(&meta, thread_id, body, fmt);
    }

    build_fallback_unread_alert_card(message_id, thread_id, body, metadata, fmt)
}

/// Builds a pure [`DisplayCard`] IR for a synthetic unread-timeout alert [`MessageRecord`].
#[must_use]
pub fn build_unread_alert_card(msg: &MessageRecord, fmt: &DisplayFormat) -> DisplayCard {
    build_unread_alert_card_parts(
        msg.id.as_i64(),
        msg.thread_id.as_deref(),
        &msg.body,
        &msg.metadata,
        fmt,
    )
}

/// Formats a synthetic unread-timeout alert [`MessageRecord`] using [`DisplayFormat`],
/// [`RenderTarget`], and an optional detected `terminal_width`.
#[must_use]
pub fn format_unread_alert_with_style(
    msg: &MessageRecord,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    render_card(
        &build_unread_alert_card(msg, fmt),
        &CardRenderContext {
            fmt,
            target,
            terminal_width,
        },
    )
}

/// Formats a synthetic unread-timeout alert [`MessageRecord`] using [`DisplayFormat`] and
/// [`RenderTarget`] with unknown terminal width (uses `fmt.rule_fallback_width`).
#[must_use]
pub fn format_unread_alert(
    msg: &MessageRecord,
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    format_unread_alert_with_style(msg, fmt, target, None)
}

/// Formats a synthetic unread-timeout alert [`MessageRecord`] as compact plain text using
/// [`DisplayFormat`] (used for MCP Channels and local event bridges).
#[must_use]
pub fn format_unread_alert_plain_with_style(msg: &MessageRecord, fmt: &DisplayFormat) -> String {
    format_unread_alert_with_style(msg, fmt, RenderTarget::Plain, None)
}

fn build_structured_ack_timeout_alert_card(
    meta: &AckTimeoutAlertMeta,
    thread_id: Option<&str>,
    body: &str,
    fmt: &DisplayFormat,
) -> DisplayCard {
    let waited = format_duration_seconds(meta.waited_seconds);
    let prefix = format!(
        "{} Ack lease expired after {waited}:",
        fmt.unread_alert_prefix
    );
    let badges = [
        Some(DisplayBadge {
            emoji: fmt.session_emoji.clone(),
            value: meta.original_to_session.as_str().to_owned(),
            style: BadgeStyle::Code,
        }),
        thread_badge(thread_id, fmt),
        Some(DisplayBadge {
            emoji: fmt.sequence_emoji.clone(),
            value: meta.original_message_id.to_string(),
            style: BadgeStyle::Code,
        }),
    ]
    .into_iter()
    .flatten()
    .collect();

    let raw_lines = normalized_body_lines(body);
    let body_lines = if raw_lines.len() > 1 {
        raw_lines.into_iter().map(ToOwned::to_owned).collect()
    } else {
        Vec::new()
    };

    let remote_node = PeerAddress::parse(meta.original_to_session.as_str())
        .ok()
        .and_then(|addr| addr.node().cloned());
    let suffix = match meta.recipient_status {
        Some(status) => format!("(still {}, {})", meta.ack_state.as_str(), status.as_str()),
        None => match remote_node {
            Some(node) => format!("(still {} on peer {node})", meta.ack_state.as_str()),
            None => format!("(still {})", meta.ack_state.as_str()),
        },
    };

    DisplayCard {
        prefix,
        badges,
        suffix: Some(suffix),
        recipients: None,
        body_lines,
        warnings: Vec::new(),
        underline_when_empty: false,
    }
}

fn build_fallback_ack_timeout_alert_card(
    message_id: i64,
    thread_id: Option<&str>,
    body: &str,
    metadata: &BTreeMap<String, String>,
    fmt: &DisplayFormat,
) -> DisplayCard {
    let prefix = metadata
        .get(ALERT_META_WAITED_SECONDS_KEY)
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map_or_else(
            || format!("{} Ack lease expired:", fmt.unread_alert_prefix),
            |secs| {
                format!(
                    "{} Ack lease expired after {}:",
                    fmt.unread_alert_prefix,
                    format_duration_seconds(secs)
                )
            },
        );

    let session_badge = metadata
        .get(ALERT_META_ORIGINAL_TO_SESSION_KEY)
        .and_then(|raw| SessionId::parse(raw).ok())
        .map(|session| DisplayBadge {
            emoji: fmt.session_emoji.clone(),
            value: session.as_str().to_owned(),
            style: BadgeStyle::Code,
        });

    let seq_id = metadata
        .get(ALERT_META_ORIGINAL_MESSAGE_ID_KEY)
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .and_then(|id| MessageId::new(id).ok())
        .map_or(message_id, MessageId::as_i64);
    let seq_badge = DisplayBadge {
        emoji: fmt.sequence_emoji.clone(),
        value: seq_id.to_string(),
        style: BadgeStyle::Code,
    };

    let badges = [session_badge, thread_badge(thread_id, fmt), Some(seq_badge)]
        .into_iter()
        .flatten()
        .collect();

    let ack_state = metadata
        .get(ALERT_META_ACK_STATE_KEY)
        .and_then(|raw| AckState::parse(raw).ok())
        .map(AckState::as_str);
    let recipient_status = metadata
        .get(ALERT_META_RECIPIENT_STATUS_KEY)
        .and_then(|raw| RecipientStatus::parse(raw).ok())
        .map(RecipientStatus::as_str);
    let suffix = match (ack_state, recipient_status) {
        (Some(ack), Some(status)) => Some(format!("(still {ack}, {status})")),
        (Some(ack), None) => Some(format!("(still {ack})")),
        (None, Some(status)) => Some(format!("({status})")),
        (None, None) => None,
    };

    DisplayCard {
        prefix,
        badges,
        suffix,
        recipients: None,
        body_lines: normalized_body_lines(body)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
        warnings: Vec::new(),
        underline_when_empty: false,
    }
}

/// Builds a pure [`DisplayCard`] IR for a synthetic ack-timeout alert from raw message fields.
#[must_use]
pub fn build_ack_timeout_alert_card_parts(
    message_id: i64,
    thread_id: Option<&str>,
    body: &str,
    metadata: &BTreeMap<String, String>,
    fmt: &DisplayFormat,
) -> DisplayCard {
    if let Some(meta) = AckTimeoutAlertMeta::from_metadata(metadata) {
        return build_structured_ack_timeout_alert_card(&meta, thread_id, body, fmt);
    }

    build_fallback_ack_timeout_alert_card(message_id, thread_id, body, metadata, fmt)
}

/// Builds a pure [`DisplayCard`] IR for a synthetic ack-timeout alert [`MessageRecord`].
#[must_use]
pub fn build_ack_timeout_alert_card(msg: &MessageRecord, fmt: &DisplayFormat) -> DisplayCard {
    build_ack_timeout_alert_card_parts(
        msg.id.as_i64(),
        msg.thread_id.as_deref(),
        &msg.body,
        &msg.metadata,
        fmt,
    )
}

/// Builds a pure [`DisplayCard`] IR for any broker-originated synthetic alert
/// (`unread_timeout_alert` or `ack_timeout_alert`) from raw message fields.
#[must_use]
pub fn build_broker_alert_card_parts(
    message_id: i64,
    thread_id: Option<&str>,
    body: &str,
    metadata: &BTreeMap<String, String>,
    fmt: &DisplayFormat,
) -> DisplayCard {
    if is_ack_timeout_alert_metadata(metadata) {
        build_ack_timeout_alert_card_parts(message_id, thread_id, body, metadata, fmt)
    } else {
        build_unread_alert_card_parts(message_id, thread_id, body, metadata, fmt)
    }
}

/// Builds a pure [`DisplayCard`] IR for any broker-originated synthetic alert [`MessageRecord`].
#[must_use]
pub fn build_broker_alert_card(msg: &MessageRecord, fmt: &DisplayFormat) -> DisplayCard {
    build_broker_alert_card_parts(
        msg.id.as_i64(),
        msg.thread_id.as_deref(),
        &msg.body,
        &msg.metadata,
        fmt,
    )
}

/// Formats any broker-originated synthetic alert [`MessageRecord`] using [`DisplayFormat`],
/// [`RenderTarget`], and an optional detected `terminal_width`.
#[must_use]
pub fn format_broker_alert_with_style(
    msg: &MessageRecord,
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    render_card(
        &build_broker_alert_card(msg, fmt),
        &CardRenderContext {
            fmt,
            target,
            terminal_width,
        },
    )
}

/// Formats any broker-originated synthetic alert [`MessageRecord`] as compact plain text using
/// [`DisplayFormat`].
#[must_use]
pub fn format_broker_alert_plain_with_style(msg: &MessageRecord, fmt: &DisplayFormat) -> String {
    format_broker_alert_with_style(msg, fmt, RenderTarget::Plain, None)
}
