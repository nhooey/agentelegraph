//! Pure intermediate representation (IR) and compact single-line renderer for
//! piggybacked [`CallerAwareness`] footers.

use crate::core::model::{DeliveryState, MessageId, RecipientStatus, SessionId};
use crate::core::query::{
    CallerAwareness, PendingOutboundSummary, ResolvedOutboundState, ResolvedOutboundSummary,
};
use crate::util::ansi::strip_ansi;

use super::format::{DisplayFormat, format_duration_seconds};
use super::wrap::truncate_display_width;

/// Maximum visible terminal columns rendered for a thread subject inside a
/// single-line caller awareness footer before truncating with `…`.
pub const MAX_AWARENESS_THREAD_WIDTH: usize = 48;

/// One pending or `queued_for_peer` outbound message projected for the caller awareness footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundAwarenessItem {
    pub message_id: MessageId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub delivery_state: DeliveryState,
    pub recipient_status: Option<RecipientStatus>,
    pub age_seconds: u64,
    pub unread_alert_in_seconds: Option<u64>,
}

/// Outbound-unread summary segment inside [`CallerAwarenessFooter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundAwarenessSection {
    /// Total pending outbound count surfaced in the section header.
    pub total_count: usize,
    /// Individual pending outbound items displayed (capped by `display.outbound_unread_max_items`).
    pub items: Vec<OutboundAwarenessItem>,
    /// Number of additional pending outbound messages collapsed into `+N more`.
    pub overflow_count: usize,
}

/// One previously surfaced unread outbound message that has since been delivered
/// or revoked, projected for the caller awareness footer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedOutboundAwarenessItem {
    pub message_id: MessageId,
    pub to_session: SessionId,
    pub thread_id: Option<String>,
    pub state: ResolvedOutboundState,
    pub waited_seconds: Option<u64>,
}

/// Pure structured IR for the compact caller awareness footer appended below `rendered`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerAwarenessFooter {
    pub resolved: Vec<ResolvedOutboundAwarenessItem>,
    pub outbound: Option<OutboundAwarenessSection>,
    pub pending_inbound_count: Option<usize>,
}

fn normalize_awareness_thread_id(thread_id: Option<&str>) -> Option<String> {
    let raw = thread_id?;
    let stripped = strip_ansi(raw);
    let sanitized: String = stripped
        .chars()
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
        .filter(|ch| !ch.is_control())
        .collect();
    let collapsed = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(truncate_display_width(
            &collapsed,
            MAX_AWARENESS_THREAD_WIDTH,
        ))
    }
}

fn project_outbound_item(item: &PendingOutboundSummary) -> OutboundAwarenessItem {
    OutboundAwarenessItem {
        message_id: item.message_id,
        to_session: item.to_session.clone(),
        thread_id: normalize_awareness_thread_id(item.thread_id.as_deref()),
        delivery_state: item.delivery_state,
        recipient_status: item.recipient_status,
        age_seconds: item.age_seconds,
        unread_alert_in_seconds: item.unread_alert_in_seconds,
    }
}

fn project_resolved_item(item: &ResolvedOutboundSummary) -> ResolvedOutboundAwarenessItem {
    let waited_seconds = match item.state {
        ResolvedOutboundState::Delivered => item.waited_seconds,
        ResolvedOutboundState::Revoked => None,
    };
    ResolvedOutboundAwarenessItem {
        message_id: item.message_id,
        to_session: item.to_session.clone(),
        thread_id: normalize_awareness_thread_id(item.thread_id.as_deref()),
        state: item.state,
        waited_seconds,
    }
}

fn build_outbound_section(
    awareness: &CallerAwareness,
    fmt: &DisplayFormat,
) -> Option<OutboundAwarenessSection> {
    if !fmt.outbound_unread_footer || awareness.pending_outbound_total == 0 {
        return None;
    }

    if awareness.pending_outbound.is_empty() {
        return (fmt.outbound_unread_min_age_seconds == 0).then_some(OutboundAwarenessSection {
            total_count: awareness.pending_outbound_total,
            items: Vec::new(),
            overflow_count: 0,
        });
    }

    let eligible: Vec<OutboundAwarenessItem> = awareness
        .pending_outbound
        .iter()
        .filter(|item| item.age_seconds >= fmt.outbound_unread_min_age_seconds)
        .map(project_outbound_item)
        .collect();

    if eligible.is_empty() {
        return None;
    }

    // `pending_outbound` is ordered oldest-first, so once `min_age_seconds` filters out
    // any entry in the slice, every truncated entry beyond the slice is strictly younger
    // and also ineligible; clamp `total_count` to `eligible.len()`. When all returned
    // items meet `min_age_seconds > 0`, prefer `pending_outbound_aged_total` when present
    // so younger truncated messages do not inflate footer totals or `+N more` counts.
    let total_count = if eligible.len() < awareness.pending_outbound.len() {
        eligible.len()
    } else if fmt.outbound_unread_min_age_seconds > 0 {
        awareness
            .pending_outbound_aged_total
            .unwrap_or(awareness.pending_outbound_total)
            .max(eligible.len())
    } else {
        awareness.pending_outbound_total.max(eligible.len())
    };
    let max_items = fmt.outbound_unread_max_items.max(1);
    let items: Vec<OutboundAwarenessItem> = eligible.into_iter().take(max_items).collect();
    let overflow_count = total_count.saturating_sub(items.len());

    Some(OutboundAwarenessSection {
        total_count,
        items,
        overflow_count,
    })
}

/// Builds a pure [`CallerAwarenessFooter`] IR from `awareness` and `fmt`, returning `None`
/// when awareness is empty, disabled by config, or completely filtered out by min-age settings.
///
/// One-time `resolved_outbound` items always pass through regardless of `outbound_unread_footer`,
/// `outbound_unread_min_age_seconds`, or `inbound_unread_footer` so previously surfaced warnings
/// (including `⏳ ❯` unread-timeout alerts) still close cleanly.
#[must_use]
pub fn build_caller_awareness_footer(
    awareness: &CallerAwareness,
    fmt: &DisplayFormat,
) -> Option<CallerAwarenessFooter> {
    if awareness.is_empty() {
        return None;
    }

    let resolved: Vec<ResolvedOutboundAwarenessItem> = awareness
        .resolved_outbound
        .iter()
        .map(project_resolved_item)
        .collect();
    let outbound = build_outbound_section(awareness, fmt);
    let pending_inbound_count = (fmt.inbound_unread_footer && awareness.pending_inbound_count > 0)
        .then_some(awareness.pending_inbound_count);

    if resolved.is_empty() && outbound.is_none() && pending_inbound_count.is_none() {
        return None;
    }

    Some(CallerAwarenessFooter {
        resolved,
        outbound,
        pending_inbound_count,
    })
}

fn format_awareness_target(
    message_id: MessageId,
    to_session: &SessionId,
    thread_id: Option<&str>,
) -> String {
    match thread_id {
        Some(thread) => format!("#{message_id} → {to_session}: {thread}"),
        None => format!("#{message_id} → {to_session}"),
    }
}

fn render_resolved_delivered_item(item: &ResolvedOutboundAwarenessItem) -> String {
    let target =
        format_awareness_target(item.message_id, &item.to_session, item.thread_id.as_deref());
    match item.waited_seconds {
        Some(waited) => format!("{target} (after {})", format_duration_seconds(waited)),
        None => target,
    }
}

fn render_resolved_revoked_item(item: &ResolvedOutboundAwarenessItem) -> String {
    format_awareness_target(item.message_id, &item.to_session, item.thread_id.as_deref())
}

fn outbound_status_label(
    delivery_state: DeliveryState,
    recipient_status: Option<RecipientStatus>,
) -> &'static str {
    match delivery_state {
        DeliveryState::QueuedForPeer => DeliveryState::QueuedForPeer.as_str(),
        DeliveryState::Pending => {
            recipient_status.map_or(DeliveryState::Pending.as_str(), RecipientStatus::as_str)
        }
        DeliveryState::Delivered => DeliveryState::Delivered.as_str(),
        DeliveryState::Revoked => DeliveryState::Revoked.as_str(),
    }
}

fn render_outbound_item(item: &OutboundAwarenessItem) -> String {
    let target =
        format_awareness_target(item.message_id, &item.to_session, item.thread_id.as_deref());
    let status = outbound_status_label(item.delivery_state, item.recipient_status);
    let age = format_duration_seconds(item.age_seconds);
    match item.unread_alert_in_seconds {
        Some(0) => format!("{target} ({status}, {age} ago, alert due)"),
        Some(alert_secs) => format!(
            "{target} ({status}, {age} ago, alert in {})",
            format_duration_seconds(alert_secs)
        ),
        None => format!("{target} ({status}, {age} ago)"),
    }
}

fn render_outbound_section(section: &OutboundAwarenessSection) -> String {
    if section.items.is_empty() {
        return format!("⏳ Unread outbound ({})", section.total_count);
    }

    let mut parts: Vec<String> = section.items.iter().map(render_outbound_item).collect();
    if section.overflow_count > 0 {
        parts.push(format!("+{} more", section.overflow_count));
    }

    format!(
        "⏳ Unread outbound ({}): {}",
        section.total_count,
        parts.join(" · ")
    )
}

/// Projects a [`CallerAwarenessFooter`] IR into a single compact footer line.
#[must_use]
pub fn render_caller_awareness_footer(footer: &CallerAwarenessFooter) -> String {
    let mut delivered_parts = Vec::new();
    let mut revoked_parts = Vec::new();
    for item in &footer.resolved {
        match item.state {
            ResolvedOutboundState::Delivered => {
                delivered_parts.push(render_resolved_delivered_item(item));
            }
            ResolvedOutboundState::Revoked => {
                revoked_parts.push(render_resolved_revoked_item(item));
            }
        }
    }

    let mut segments = Vec::with_capacity(4);
    if !delivered_parts.is_empty() {
        segments.push(format!("✅ Read: {}", delivered_parts.join(" · ")));
    }
    if !revoked_parts.is_empty() {
        segments.push(format!("↩️ Revoked: {}", revoked_parts.join(" · ")));
    }
    if let Some(outbound) = footer.outbound.as_ref() {
        segments.push(render_outbound_section(outbound));
    }
    if let Some(inbound) = footer.pending_inbound_count {
        segments.push(format!("📬 {inbound} unread inbound waiting"));
    }
    segments.join(" | ")
}

/// Formats `awareness` according to `fmt` into an optional compact footer line.
#[must_use]
pub fn format_caller_awareness_footer(
    awareness: &CallerAwareness,
    fmt: &DisplayFormat,
) -> Option<String> {
    build_caller_awareness_footer(awareness, fmt)
        .map(|footer| render_caller_awareness_footer(&footer))
}

/// Appends the formatted caller awareness footer below `rendered` when `awareness` produces a
/// non-empty footer, leaving `rendered` untouched when `awareness` is `None`, empty, or disabled.
#[must_use]
pub fn append_awareness_footer(
    rendered: &str,
    awareness: Option<&CallerAwareness>,
    fmt: &DisplayFormat,
) -> String {
    let Some(footer) = awareness.and_then(|a| format_caller_awareness_footer(a, fmt)) else {
        return rendered.to_owned();
    };
    let trimmed = rendered.trim_end_matches('\n');
    if trimmed.is_empty() {
        footer
    } else {
        format!("{trimmed}\n\n{footer}")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::config::load_shipped_defaults;

    use super::*;

    fn shipped_display_format() -> DisplayFormat {
        load_shipped_defaults().unwrap().config.display
    }

    fn mid(id: i64) -> MessageId {
        MessageId::new(id).unwrap()
    }

    fn sid(raw: &str) -> SessionId {
        SessionId::parse(raw).unwrap()
    }

    fn pending(
        id: i64,
        to: &str,
        thread_id: Option<&str>,
        status: RecipientStatus,
        age_seconds: u64,
        unread_alert_in_seconds: Option<u64>,
    ) -> PendingOutboundSummary {
        PendingOutboundSummary {
            message_id: mid(id),
            to_session: sid(to),
            thread_id: thread_id.map(ToOwned::to_owned),
            delivery_state: DeliveryState::Pending,
            age_seconds,
            recipient_status: Some(status),
            unread_alert_in_seconds,
        }
    }

    // -----------------------------------------------------------------------
    // Structured IR semantic & edge-case tests
    // -----------------------------------------------------------------------

    #[test]
    fn empty_awareness_and_disabled_flags_build_none() {
        let fmt = shipped_display_format();
        assert_eq!(
            build_caller_awareness_footer(&CallerAwareness::default(), &fmt),
            None
        );

        let populated = CallerAwareness {
            pending_outbound: vec![pending(10, "peer-a", None, RecipientStatus::Idle, 30, None)],
            pending_outbound_total: 1,
            pending_inbound_count: 2,
            ..CallerAwareness::default()
        };

        let outbound_off = DisplayFormat {
            outbound_unread_footer: false,
            ..fmt.clone()
        };
        assert_eq!(
            build_caller_awareness_footer(&populated, &outbound_off),
            Some(CallerAwarenessFooter {
                resolved: Vec::new(),
                outbound: None,
                pending_inbound_count: Some(2),
            })
        );

        let inbound_off = DisplayFormat {
            inbound_unread_footer: false,
            ..fmt.clone()
        };
        assert_eq!(
            build_caller_awareness_footer(&populated, &inbound_off),
            Some(CallerAwarenessFooter {
                resolved: Vec::new(),
                outbound: Some(OutboundAwarenessSection {
                    total_count: 1,
                    items: vec![OutboundAwarenessItem {
                        message_id: mid(10),
                        to_session: sid("peer-a"),
                        thread_id: None,
                        delivery_state: DeliveryState::Pending,
                        recipient_status: Some(RecipientStatus::Idle),
                        age_seconds: 30,
                        unread_alert_in_seconds: None,
                    }],
                    overflow_count: 0,
                }),
                pending_inbound_count: None,
            })
        );

        let both_off = DisplayFormat {
            outbound_unread_footer: false,
            inbound_unread_footer: false,
            ..fmt
        };
        assert_eq!(build_caller_awareness_footer(&populated, &both_off), None);
    }

    #[test]
    fn min_age_filtering_adjusts_totals_and_suppresses_young_messages() {
        let fmt = DisplayFormat {
            outbound_unread_min_age_seconds: 30,
            ..shipped_display_format()
        };
        let awareness = CallerAwareness {
            pending_outbound: vec![
                pending(
                    1,
                    "peer-a",
                    Some("  review  "),
                    RecipientStatus::Idle,
                    45,
                    Some(15),
                ),
                pending(
                    2,
                    "peer-b",
                    Some("   "),
                    RecipientStatus::Listening,
                    30,
                    None,
                ),
                pending(3, "peer-c", None, RecipientStatus::Stale, 29, None),
            ],
            pending_outbound_total: 3,
            pending_inbound_count: 0,
            ..CallerAwareness::default()
        };

        let footer = build_caller_awareness_footer(&awareness, &fmt).unwrap();
        let outbound = footer.outbound.unwrap();
        assert_eq!(outbound.total_count, 2);
        assert_eq!(outbound.overflow_count, 0);
        assert_eq!(outbound.items.len(), 2);
        assert_eq!(outbound.items[0].message_id, mid(1));
        assert_eq!(outbound.items[0].thread_id.as_deref(), Some("review"));
        assert_eq!(outbound.items[0].unread_alert_in_seconds, Some(15));
        assert_eq!(outbound.items[1].message_id, mid(2));
        assert_eq!(outbound.items[1].thread_id, None);
        assert_eq!(footer.pending_inbound_count, None);

        // When every outbound item is below min_age, outbound disappears cleanly.
        let all_young = CallerAwareness {
            pending_outbound: vec![pending(4, "peer-d", None, RecipientStatus::Idle, 10, None)],
            pending_outbound_total: 1,
            pending_inbound_count: 0,
            ..CallerAwareness::default()
        };
        assert_eq!(build_caller_awareness_footer(&all_young, &fmt), None);

        // Inbound still renders even when all outbound items are filtered out.
        let young_with_inbound = CallerAwareness {
            pending_inbound_count: 1,
            ..all_young
        };
        assert_eq!(
            build_caller_awareness_footer(&young_with_inbound, &fmt),
            Some(CallerAwarenessFooter {
                resolved: Vec::new(),
                outbound: None,
                pending_inbound_count: Some(1),
            })
        );
    }

    #[test]
    fn truncation_and_store_overflow_compute_accurate_more_counts() {
        let base_fmt = DisplayFormat {
            outbound_unread_min_age_seconds: 0,
            ..shipped_display_format()
        };

        // Local truncation by outbound_unread_max_items.
        let awareness = CallerAwareness {
            pending_outbound: vec![
                pending(1, "peer-a", None, RecipientStatus::Idle, 90, None),
                pending(2, "peer-b", None, RecipientStatus::Listening, 60, None),
                pending(3, "peer-c", None, RecipientStatus::Stale, 20, None),
            ],
            pending_outbound_total: 3,
            pending_inbound_count: 0,
            ..CallerAwareness::default()
        };
        let cap_two = DisplayFormat {
            outbound_unread_max_items: 2,
            ..base_fmt.clone()
        };
        let footer = build_caller_awareness_footer(&awareness, &cap_two).unwrap();
        let outbound = footer.outbound.unwrap();
        assert_eq!(outbound.total_count, 3);
        assert_eq!(outbound.items.len(), 2);
        assert_eq!(outbound.overflow_count, 1);

        // Store pre-truncation (total exceeds returned slice) plus min-age filtering:
        // because `pending_outbound` is oldest-first, filtering out item #2 (age 5s < 10s)
        // proves all truncated items beyond the slice are also younger than 10s, so
        // `total_count` clamps to `eligible.len()` (1) with zero overflow.
        let pre_truncated = CallerAwareness {
            pending_outbound: vec![
                pending(1, "peer-a", None, RecipientStatus::Idle, 90, Some(0)),
                pending(2, "peer-b", None, RecipientStatus::Idle, 5, None),
            ],
            pending_outbound_total: 7,
            pending_inbound_count: 0,
            ..CallerAwareness::default()
        };
        let min_age_fmt = DisplayFormat {
            outbound_unread_min_age_seconds: 10,
            outbound_unread_max_items: 5,
            ..base_fmt.clone()
        };
        let filtered_footer = build_caller_awareness_footer(&pre_truncated, &min_age_fmt).unwrap();
        let filtered_outbound = filtered_footer.outbound.unwrap();
        assert_eq!(filtered_outbound.total_count, 1);
        assert_eq!(filtered_outbound.items.len(), 1);
        assert_eq!(filtered_outbound.items[0].unread_alert_in_seconds, Some(0));
        assert_eq!(filtered_outbound.overflow_count, 0);

        // When no item in the truncated slice is filtered out by min-age, the store total
        // is preserved for `+N more`.
        let pre_truncated_all_old = CallerAwareness {
            pending_outbound: vec![
                pending(1, "peer-a", None, RecipientStatus::Idle, 90, Some(0)),
                pending(2, "peer-b", None, RecipientStatus::Idle, 40, None),
            ],
            pending_outbound_total: 7,
            pending_inbound_count: 0,
            ..CallerAwareness::default()
        };
        let all_old_footer =
            build_caller_awareness_footer(&pre_truncated_all_old, &min_age_fmt).unwrap();
        let all_old_outbound = all_old_footer.outbound.unwrap();
        assert_eq!(all_old_outbound.total_count, 7);
        assert_eq!(all_old_outbound.items.len(), 2);
        assert_eq!(all_old_outbound.overflow_count, 5);

        // When `pending_outbound_aged_total` is present alongside a non-zero `min_age_seconds`,
        // footer totals and `+N more` exclude younger truncated messages, while `min_age_seconds: 0`
        // still displays the full `pending_outbound_total`.
        let pre_truncated_mixed_tail = CallerAwareness {
            pending_outbound_aged_total: Some(3),
            ..pre_truncated_all_old
        };
        let aged_footer =
            build_caller_awareness_footer(&pre_truncated_mixed_tail, &min_age_fmt).unwrap();
        let aged_outbound = aged_footer.outbound.unwrap();
        assert_eq!(aged_outbound.total_count, 3);
        assert_eq!(aged_outbound.items.len(), 2);
        assert_eq!(aged_outbound.overflow_count, 1);

        let immediate_footer =
            build_caller_awareness_footer(&pre_truncated_mixed_tail, &base_fmt).unwrap();
        let immediate_outbound = immediate_footer.outbound.unwrap();
        assert_eq!(immediate_outbound.total_count, 7);
        assert_eq!(immediate_outbound.overflow_count, 5);

        // Count-only fallback when pending_outbound is empty but pending_outbound_total > 0.
        let count_only = CallerAwareness {
            pending_outbound: Vec::new(),
            pending_outbound_total: 4,
            pending_inbound_count: 0,
            ..CallerAwareness::default()
        };
        let count_footer = build_caller_awareness_footer(&count_only, &base_fmt).unwrap();
        assert_eq!(
            count_footer.outbound,
            Some(OutboundAwarenessSection {
                total_count: 4,
                items: Vec::new(),
                overflow_count: 0,
            })
        );
    }

    // -----------------------------------------------------------------------
    // Concise projection checks
    // -----------------------------------------------------------------------

    #[test]
    fn projects_compact_outbound_alert_overflow_and_inbound_footer_lines() {
        let default_fmt = shipped_display_format();
        assert_eq!(default_fmt.outbound_unread_min_age_seconds, 30);
        let fmt = DisplayFormat {
            outbound_unread_min_age_seconds: 0,
            ..default_fmt.clone()
        };

        let basic = CallerAwareness {
            pending_outbound: vec![
                pending(
                    225,
                    "peer-a",
                    Some("research"),
                    RecipientStatus::Idle,
                    42,
                    None,
                ),
                pending(228, "peer-b", None, RecipientStatus::Listening, 5, None),
            ],
            pending_outbound_total: 2,
            pending_inbound_count: 0,
            ..CallerAwareness::default()
        };
        assert_eq!(
            format_caller_awareness_footer(&basic, &fmt).as_deref(),
            Some(
                "⏳ Unread outbound (2): #225 → peer-a: research (idle, 42s ago) · #228 → peer-b (listening, 5s ago)"
            )
        );
        // Under the shipped 30s default, item #228 (5s ago) is suppressed from the footer while #225 (42s ago) renders.
        assert_eq!(
            format_caller_awareness_footer(&basic, &default_fmt).as_deref(),
            Some("⏳ Unread outbound (1): #225 → peer-a: research (idle, 42s ago)")
        );

        let rich = CallerAwareness {
            pending_outbound: vec![
                pending(
                    225,
                    "peer-a",
                    Some("research"),
                    RecipientStatus::Idle,
                    42,
                    Some(138),
                ),
                pending(228, "peer-b", None, RecipientStatus::Stale, 300, Some(0)),
            ],
            pending_outbound_total: 5,
            pending_inbound_count: 1,
            ..CallerAwareness::default()
        };
        assert_eq!(
            format_caller_awareness_footer(&rich, &fmt).as_deref(),
            Some(
                "⏳ Unread outbound (5): #225 → peer-a: research (idle, 42s ago, alert in 2m 18s) · #228 → peer-b (stale, 5m ago, alert due) · +3 more | 📬 1 unread inbound waiting"
            )
        );
    }

    #[test]
    fn caller_awareness_ir_and_projection_surface_unread_alert_countdowns_cleanly() {
        let fmt = DisplayFormat {
            outbound_unread_min_age_seconds: 0,
            ..shipped_display_format()
        };
        let awareness = CallerAwareness {
            pending_outbound: vec![
                pending(101, "peer-a", None, RecipientStatus::Idle, 10, Some(290)),
                pending(102, "peer-b", None, RecipientStatus::Stale, 300, Some(0)),
                pending(
                    103,
                    "peer-c",
                    Some("Deploy"),
                    RecipientStatus::Listening,
                    15,
                    None,
                ),
            ],
            pending_outbound_total: 3,
            pending_inbound_count: 0,
            ..CallerAwareness::default()
        };

        let footer = build_caller_awareness_footer(&awareness, &fmt).unwrap();
        let outbound = footer.outbound.as_ref().unwrap();
        assert_eq!(outbound.items[0].unread_alert_in_seconds, Some(290));
        assert_eq!(outbound.items[1].unread_alert_in_seconds, Some(0));
        assert_eq!(outbound.items[2].unread_alert_in_seconds, None);

        assert_eq!(
            render_caller_awareness_footer(&footer),
            "⏳ Unread outbound (3): #101 → peer-a (idle, 10s ago, alert in 4m 50s) · #102 → peer-b (stale, 5m ago, alert due) · #103 → peer-c: Deploy (listening, 15s ago)"
        );
    }

    #[test]
    fn append_awareness_footer_preserves_rendered_when_empty_and_separates_cleanly() {
        let fmt = shipped_display_format();
        let card = "> 📤 ❯❯❯ 🤖·`peer-a`  🔖·`225`\n> ────\n> hello";

        assert_eq!(append_awareness_footer(card, None, &fmt), card);
        assert_eq!(
            append_awareness_footer(card, Some(&CallerAwareness::default()), &fmt),
            card
        );

        let inbound_only = CallerAwareness {
            pending_outbound: Vec::new(),
            pending_outbound_total: 0,
            pending_inbound_count: 1,
            ..CallerAwareness::default()
        };
        assert_eq!(
            append_awareness_footer(card, Some(&inbound_only), &fmt),
            format!("{card}\n\n📬 1 unread inbound waiting")
        );
        assert_eq!(
            append_awareness_footer("", Some(&inbound_only), &fmt),
            "📬 1 unread inbound waiting"
        );
    }

    #[test]
    fn resolved_outbound_ir_and_rendering_handle_delivered_revoked_escaping_and_disabled_footers() {
        let fmt = shipped_display_format();

        // 1. Delivered + revoked items render even when pending_outbound is empty and BOTH
        //    outbound/inbound footers are disabled (e.g. after an `⏳ ❯` unread-timeout alert).
        let both_off = DisplayFormat {
            outbound_unread_footer: false,
            inbound_unread_footer: false,
            ..fmt.clone()
        };
        let resolved_only = CallerAwareness {
            resolved_outbound: vec![
                ResolvedOutboundSummary {
                    message_id: mid(3023),
                    to_session: sid("github-config"),
                    thread_id: Some("\x1b[31m  release\nplan  \x1b[0m".to_owned()),
                    state: ResolvedOutboundState::Delivered,
                    waited_seconds: Some(102),
                },
                ResolvedOutboundSummary {
                    message_id: mid(3024),
                    to_session: sid("peer-b"),
                    thread_id: Some("   ".to_owned()),
                    state: ResolvedOutboundState::Revoked,
                    waited_seconds: Some(99), // ignored for revoked
                },
            ],
            ..CallerAwareness::default()
        };
        let footer = build_caller_awareness_footer(&resolved_only, &both_off).unwrap();
        assert_eq!(
            footer,
            CallerAwarenessFooter {
                resolved: vec![
                    ResolvedOutboundAwarenessItem {
                        message_id: mid(3023),
                        to_session: sid("github-config"),
                        thread_id: Some("release plan".to_owned()),
                        state: ResolvedOutboundState::Delivered,
                        waited_seconds: Some(102),
                    },
                    ResolvedOutboundAwarenessItem {
                        message_id: mid(3024),
                        to_session: sid("peer-b"),
                        thread_id: None,
                        state: ResolvedOutboundState::Revoked,
                        waited_seconds: None,
                    },
                ],
                outbound: None,
                pending_inbound_count: None,
            }
        );
        assert_eq!(
            render_caller_awareness_footer(&footer),
            "✅ Read: #3023 → github-config: release plan (after 1m 42s) | ↩️ Revoked: #3024 → peer-b"
        );

        // 2. Multiple delivered items group with ` · ` alongside remaining pending outbound and inbound.
        let combined = CallerAwareness {
            pending_outbound: vec![pending(
                400,
                "peer-c",
                None,
                RecipientStatus::Idle,
                45,
                None,
            )],
            pending_outbound_total: 1,
            pending_outbound_aged_total: None,
            pending_inbound_count: 2,
            resolved_outbound: vec![
                ResolvedOutboundSummary {
                    message_id: mid(398),
                    to_session: sid("peer-a"),
                    thread_id: None,
                    state: ResolvedOutboundState::Delivered,
                    waited_seconds: Some(0),
                },
                ResolvedOutboundSummary {
                    message_id: mid(399),
                    to_session: sid("peer-b"),
                    thread_id: Some("sync".to_owned()),
                    state: ResolvedOutboundState::Delivered,
                    waited_seconds: Some(75),
                },
            ],
        };
        assert_eq!(
            format_caller_awareness_footer(&combined, &fmt).as_deref(),
            Some(
                "✅ Read: #398 → peer-a (after 0s) · #399 → peer-b: sync (after 1m 15s) | ⏳ Unread outbound (1): #400 → peer-c (idle, 45s ago) | 📬 2 unread inbound waiting"
            )
        );

        // 3. Non-whitespace control characters (e.g. BEL `\x07`, BS `\x08`, DEL `\x7f`) are
        //    stripped from both pending and resolved thread labels while newlines still collapse
        //    to spaces, and control-only labels collapse cleanly to `None`.
        let with_controls = CallerAwareness {
            pending_outbound: vec![pending(
                501,
                "peer-a",
                Some("alert\x07\x08\nnext\x7f"),
                RecipientStatus::Idle,
                40,
                None,
            )],
            pending_outbound_total: 1,
            resolved_outbound: vec![
                ResolvedOutboundSummary {
                    message_id: mid(500),
                    to_session: sid("peer-b"),
                    thread_id: Some("\x07\x08\u{0085}ok\x00\tdone".to_owned()),
                    state: ResolvedOutboundState::Delivered,
                    waited_seconds: Some(35),
                },
                ResolvedOutboundSummary {
                    message_id: mid(502),
                    to_session: sid("peer-c"),
                    thread_id: Some("\x07\x08\x7f".to_owned()),
                    state: ResolvedOutboundState::Revoked,
                    waited_seconds: None,
                },
            ],
            ..CallerAwareness::default()
        };
        let sanitized_footer = build_caller_awareness_footer(&with_controls, &fmt).unwrap();
        assert_eq!(
            sanitized_footer.outbound.as_ref().unwrap().items[0]
                .thread_id
                .as_deref(),
            Some("alert next")
        );
        assert_eq!(
            sanitized_footer.resolved[0].thread_id.as_deref(),
            Some("ok done")
        );
        assert_eq!(sanitized_footer.resolved[1].thread_id, None);
    }

    #[test]
    fn queued_for_peer_and_remote_pending_outbound_render_honest_labels_without_stale() {
        let fmt = DisplayFormat {
            outbound_unread_min_age_seconds: 0,
            outbound_unread_max_items: 3,
            ..shipped_display_format()
        };
        let awareness = CallerAwareness {
            pending_outbound: vec![
                PendingOutboundSummary {
                    message_id: mid(42),
                    to_session: sid("agnes@laptop-2"),
                    thread_id: None,
                    delivery_state: DeliveryState::QueuedForPeer,
                    age_seconds: 120,
                    recipient_status: None,
                    unread_alert_in_seconds: None,
                },
                PendingOutboundSummary {
                    message_id: mid(43),
                    to_session: sid("ops@laptop-3"),
                    thread_id: Some("sync".to_owned()),
                    delivery_state: DeliveryState::QueuedForPeer,
                    age_seconds: 90,
                    recipient_status: None,
                    unread_alert_in_seconds: Some(30),
                },
                PendingOutboundSummary {
                    message_id: mid(44),
                    to_session: sid("agnes@laptop-2"),
                    thread_id: None,
                    delivery_state: DeliveryState::Pending,
                    age_seconds: 45,
                    recipient_status: None,
                    unread_alert_in_seconds: Some(0),
                },
                pending(45, "local-bob", None, RecipientStatus::Idle, 20, None),
            ],
            pending_outbound_total: 4,
            pending_outbound_aged_total: None,
            pending_inbound_count: 0,
            resolved_outbound: Vec::new(),
        };

        let footer = build_caller_awareness_footer(&awareness, &fmt).unwrap();
        let outbound = footer.outbound.as_ref().unwrap();
        assert_eq!(outbound.total_count, 4);
        assert_eq!(outbound.items.len(), 3);
        assert_eq!(outbound.overflow_count, 1);
        assert_eq!(
            outbound.items[0].delivery_state,
            DeliveryState::QueuedForPeer
        );
        assert_eq!(outbound.items[0].recipient_status, None);
        assert_eq!(outbound.items[2].delivery_state, DeliveryState::Pending);
        assert_eq!(outbound.items[2].recipient_status, None);

        let rendered = render_caller_awareness_footer(&footer);
        assert!(!rendered.contains("stale"));
        assert_eq!(
            rendered,
            "⏳ Unread outbound (4): #42 → agnes@laptop-2 (queued_for_peer, 2m ago) · #43 → ops@laptop-3: sync (queued_for_peer, 1m 30s ago, alert in 30s) · #44 → agnes@laptop-2 (pending, 45s ago, alert due) · +1 more"
        );
    }
}
