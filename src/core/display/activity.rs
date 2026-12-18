//! Aligned terminal and Markdown formatting for strictly metadata-only [`ActivitySnapshot`] views.

use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, CellAlignment, Color, Table};

use crate::core::model::{
    AckState, ActivitySnapshot, ConversationActivityRow, DeliveryState, RecipientStatus,
    WaitingRequestRow,
};

use super::format::{RenderTarget, format_humantime_ms};

/// Formats an [`ActivitySnapshot`] for terminal, plain, or Markdown output.
///
/// When `snapshot.waiting_only` is `true`, the active conversations section is omitted and only
/// the waiting requests section is rendered.
#[must_use]
pub fn format_activity_snapshot(snapshot: &ActivitySnapshot, target: RenderTarget) -> String {
    let waiting = render_waiting_section(snapshot, target);
    if snapshot.waiting_only {
        return waiting;
    }
    let conversations = render_conversations_section(snapshot, target);
    format!("{conversations}\n\n{waiting}")
}

fn format_window_seconds(window_seconds: u64) -> String {
    if window_seconds == 0 {
        "0s".to_owned()
    } else {
        format_humantime_ms(window_seconds.saturating_mul(1_000))
    }
}

fn format_ack_cell(ack_state: AckState, ack_expired: bool) -> String {
    if ack_expired {
        format!("{} (EXPIRED)", ack_state.as_str())
    } else {
        ack_state.as_str().to_owned()
    }
}

fn format_section_header(title: &str, target: RenderTarget) -> String {
    match target {
        RenderTarget::Markdown => format!("### {title}"),
        RenderTarget::Terminal { color: true } => format!("\x1b[1m{title}\x1b[0m"),
        RenderTarget::Plain | RenderTarget::Terminal { color: false } => title.to_owned(),
    }
}

fn header_cell(label: &str, alignment: Option<CellAlignment>, color: bool) -> Cell {
    let cell = match alignment {
        Some(align) => Cell::new(label).set_alignment(align),
        None => Cell::new(label),
    };
    if color {
        cell.add_attribute(Attribute::Bold)
    } else {
        cell
    }
}

fn render_conversations_section(snapshot: &ActivitySnapshot, target: RenderTarget) -> String {
    let window = format_window_seconds(snapshot.window_seconds);
    let title = format!(
        "Active conversations ({}, window {window})",
        snapshot.conversations.len()
    );
    let header = format_section_header(&title, target);
    if snapshot.conversations.is_empty() {
        return format!("{header}\nNo active conversations.");
    }

    match target {
        RenderTarget::Markdown => {
            let md_rows = snapshot
                .conversations
                .iter()
                .map(|row| {
                    let thread = row
                        .thread_id
                        .as_deref()
                        .map_or_else(|| "-".to_owned(), |t| format!("`{t}`"));
                    format!(
                        "| `{}` | `{}` | {} | {} | `{}` | {} |",
                        row.from_session,
                        row.to_session,
                        thread,
                        row.message_count,
                        row.latest_status.as_str(),
                        format_humantime_ms(row.idle_ms),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{header}\n\n| From | To | Thread | Messages | Latest | Idle |\n| --- | --- | --- | ---: | --- | ---: |\n{md_rows}"
            )
        }
        RenderTarget::Plain | RenderTarget::Terminal { .. } => {
            let color = matches!(target, RenderTarget::Terminal { color: true });
            let table = build_conversations_table(&snapshot.conversations, color);
            format!("{header}\n{table}")
        }
    }
}

fn build_conversations_table(rows: &[ConversationActivityRow], color: bool) -> Table {
    let mut table = Table::new();
    table.load_preset(UTF8_FULL).force_no_tty();
    if color {
        table.enforce_styling();
    }
    table.set_header([
        header_cell("From", None, color),
        header_cell("To", None, color),
        header_cell("Thread", None, color),
        header_cell("Messages", Some(CellAlignment::Right), color),
        header_cell("Latest", None, color),
        header_cell("Idle", Some(CellAlignment::Right), color),
    ]);
    for row in rows {
        let from_cell = if color {
            Cell::new(row.from_session.as_str()).fg(Color::Cyan)
        } else {
            Cell::new(row.from_session.as_str())
        };
        let to_cell = if color {
            Cell::new(row.to_session.as_str()).fg(Color::Cyan)
        } else {
            Cell::new(row.to_session.as_str())
        };
        let thread = row.thread_id.as_deref().unwrap_or("-");
        let status_cell = style_delivery_state(row.latest_status, color);
        table.add_row([
            from_cell,
            to_cell,
            Cell::new(thread),
            Cell::new(row.message_count).set_alignment(CellAlignment::Right),
            status_cell,
            Cell::new(format_humantime_ms(row.idle_ms)).set_alignment(CellAlignment::Right),
        ]);
    }
    table
}

fn render_waiting_section(snapshot: &ActivitySnapshot, target: RenderTarget) -> String {
    let expired_count = snapshot
        .waiting_requests
        .iter()
        .filter(|row| row.ack_expired)
        .count();
    let title = if expired_count > 0 {
        format!(
            "Waiting requests ({}, {expired_count} ack expired)",
            snapshot.waiting_requests.len()
        )
    } else {
        format!("Waiting requests ({})", snapshot.waiting_requests.len())
    };
    let header = format_section_header(&title, target);
    if snapshot.waiting_requests.is_empty() {
        return format!("{header}\nNo waiting requests.");
    }

    match target {
        RenderTarget::Markdown => {
            let md_rows = snapshot
                .waiting_requests
                .iter()
                .map(|row| {
                    let thread = row
                        .thread_id
                        .as_deref()
                        .map_or_else(|| "-".to_owned(), |t| format!("`{t}`"));
                    let ack = format_ack_cell(row.ack_state, row.ack_expired);
                    format!(
                        "| {} | `{}` | `{}` | {} | `{}` | `{}` | {} | {} | `{}` |",
                        row.message_id,
                        row.from_session,
                        row.to_session,
                        thread,
                        row.delivery_state.as_str(),
                        ack,
                        row.delivery_attempts,
                        format_humantime_ms(row.waiting_ms),
                        row.recipient_status.as_str(),
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!(
                "{header}\n\n| ID | From | To | Thread | State | Ack | Attempts | Waiting | Recipient |\n| ---: | --- | --- | --- | --- | --- | ---: | ---: | --- |\n{md_rows}"
            )
        }
        RenderTarget::Plain | RenderTarget::Terminal { .. } => {
            let color = matches!(target, RenderTarget::Terminal { color: true });
            let table = build_waiting_table(&snapshot.waiting_requests, color);
            format!("{header}\n{table}")
        }
    }
}

fn build_waiting_table(rows: &[WaitingRequestRow], color: bool) -> Table {
    let mut table = Table::new();
    table.load_preset(UTF8_FULL).force_no_tty();
    if color {
        table.enforce_styling();
    }
    table.set_header([
        header_cell("ID", Some(CellAlignment::Right), color),
        header_cell("From", None, color),
        header_cell("To", None, color),
        header_cell("Thread", None, color),
        header_cell("State", None, color),
        header_cell("Ack", None, color),
        header_cell("Attempts", Some(CellAlignment::Right), color),
        header_cell("Waiting", Some(CellAlignment::Right), color),
        header_cell("Recipient", None, color),
    ]);
    for row in rows {
        let from_cell = if color {
            Cell::new(row.from_session.as_str()).fg(Color::Cyan)
        } else {
            Cell::new(row.from_session.as_str())
        };
        let to_cell = if color {
            Cell::new(row.to_session.as_str()).fg(Color::Cyan)
        } else {
            Cell::new(row.to_session.as_str())
        };
        let thread = row.thread_id.as_deref().unwrap_or("-");
        let state_cell = style_delivery_state(row.delivery_state, color);
        let ack_text = format_ack_cell(row.ack_state, row.ack_expired);
        let ack_cell = if color && row.ack_expired {
            Cell::new(ack_text)
                .fg(Color::Red)
                .add_attribute(Attribute::Bold)
        } else {
            Cell::new(ack_text)
        };
        let recipient_cell = style_recipient_status(row.recipient_status, color);
        table.add_row([
            Cell::new(row.message_id).set_alignment(CellAlignment::Right),
            from_cell,
            to_cell,
            Cell::new(thread),
            state_cell,
            ack_cell,
            Cell::new(row.delivery_attempts).set_alignment(CellAlignment::Right),
            Cell::new(format_humantime_ms(row.waiting_ms)).set_alignment(CellAlignment::Right),
            recipient_cell,
        ]);
    }
    table
}

fn style_delivery_state(state: DeliveryState, color: bool) -> Cell {
    let cell = Cell::new(state.as_str());
    if !color {
        return cell;
    }
    match state {
        DeliveryState::Pending => cell.fg(Color::Yellow),
        DeliveryState::Delivered => cell.fg(Color::Green),
        DeliveryState::Revoked => cell.fg(Color::DarkGrey),
    }
}

fn style_recipient_status(status: RecipientStatus, color: bool) -> Cell {
    let cell = Cell::new(status.as_str());
    if !color {
        return cell;
    }
    match status {
        RecipientStatus::Listening => cell.fg(Color::Green),
        RecipientStatus::Idle => cell.fg(Color::Yellow),
        RecipientStatus::Stale => cell.fg(Color::Red),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::core::model::{MessageId, SessionId, TimestampMs};

    use super::*;

    fn sid(raw: &str) -> SessionId {
        SessionId::parse(raw).unwrap()
    }

    fn ts(ms: i64) -> TimestampMs {
        TimestampMs::new(ms).unwrap()
    }

    fn sample_snapshot(waiting_only: bool) -> ActivitySnapshot {
        let conversations = if waiting_only {
            Vec::new()
        } else {
            vec![
                ConversationActivityRow {
                    from_session: sid("hank"),
                    to_session: sid("agnes"),
                    thread_id: Some("Deploy".to_owned()),
                    message_count: 3,
                    latest_status: DeliveryState::Delivered,
                    last_activity_at: ts(1_700_000_000_000),
                    idle_ms: 12_000,
                },
                ConversationActivityRow {
                    from_session: sid("ops"),
                    to_session: sid("hank"),
                    thread_id: None,
                    message_count: 1,
                    latest_status: DeliveryState::Pending,
                    last_activity_at: ts(1_699_999_742_000),
                    idle_ms: 258_000,
                },
            ]
        };
        let waiting_requests = vec![
            WaitingRequestRow {
                message_id: MessageId::new(11).unwrap(),
                from_session: sid("hank"),
                to_session: sid("agnes"),
                thread_id: Some("Release".to_owned()),
                delivery_state: DeliveryState::Delivered,
                ack_state: AckState::Unacked,
                ack_expired: true,
                delivery_attempts: 1,
                waiting_ms: 3_900_000,
                recipient_status: RecipientStatus::Stale,
            },
            WaitingRequestRow {
                message_id: MessageId::new(12).unwrap(),
                from_session: sid("ops"),
                to_session: sid("hank"),
                thread_id: None,
                delivery_state: DeliveryState::Pending,
                ack_state: AckState::Unacked,
                ack_expired: false,
                delivery_attempts: 0,
                waiting_ms: 258_000,
                recipient_status: RecipientStatus::Idle,
            },
            WaitingRequestRow {
                message_id: MessageId::new(13).unwrap(),
                from_session: sid("agnes"),
                to_session: sid("ops"),
                thread_id: Some("Smoke".to_owned()),
                delivery_state: DeliveryState::Delivered,
                ack_state: AckState::Started,
                ack_expired: false,
                delivery_attempts: 1,
                waiting_ms: 12_000,
                recipient_status: RecipientStatus::Listening,
            },
        ];
        ActivitySnapshot {
            generated_at: ts(1_700_000_012_000),
            window_seconds: 3_600,
            waiting_only,
            conversations,
            waiting_requests,
        }
    }

    #[test]
    fn empty_snapshot_renders_concise_empty_messages() {
        let empty = ActivitySnapshot {
            generated_at: ts(1_700_000_000_000),
            window_seconds: 3_600,
            waiting_only: false,
            conversations: Vec::new(),
            waiting_requests: Vec::new(),
        };
        let rendered = format_activity_snapshot(&empty, RenderTarget::Terminal { color: false });
        assert!(rendered.contains("Active conversations (0, window 1h)"));
        assert!(rendered.contains("No active conversations."));
        assert!(rendered.contains("Waiting requests (0)"));
        assert!(rendered.contains("No waiting requests."));
        assert!(!rendered.contains('\x1b'));

        let waiting_only = ActivitySnapshot {
            waiting_only: true,
            ..empty
        };
        let rendered_waiting =
            format_activity_snapshot(&waiting_only, RenderTarget::Terminal { color: false });
        assert!(!rendered_waiting.contains("Active conversations"));
        assert!(rendered_waiting.contains("Waiting requests (0)"));
        assert!(rendered_waiting.contains("No waiting requests."));
    }

    #[test]
    fn populated_snapshot_renders_aligned_tables_durations_and_ack_expired_callout() {
        let snap = sample_snapshot(false);

        let plain = format_activity_snapshot(&snap, RenderTarget::Terminal { color: false });
        assert!(!plain.contains('\x1b'), "non-color terminal must omit ANSI");
        assert!(plain.contains("Active conversations (2, window 1h)"));
        assert!(plain.contains("Waiting requests (3, 1 ack expired)"));
        assert!(plain.contains('┌'), "must use UTF8_FULL box drawing");
        assert!(plain.contains("Deploy"));
        assert!(plain.contains("Release"));
        assert!(plain.contains("unacked (EXPIRED)"));
        assert!(plain.contains("1h 5m"));
        assert!(plain.contains("4m 18s"));
        assert!(plain.contains("12s"));
        assert!(plain.contains("listening"));
        assert!(plain.contains("idle"));
        assert!(plain.contains("stale"));

        let colored = format_activity_snapshot(&snap, RenderTarget::Terminal { color: true });
        assert!(colored.contains('\x1b'), "color terminal must emit ANSI");
        assert!(colored.contains("unacked (EXPIRED)"));

        let md = format_activity_snapshot(&snap, RenderTarget::Markdown);
        assert!(!md.contains('\x1b'), "Markdown must omit ANSI");
        assert!(md.contains("### Active conversations (2, window 1h)"));
        assert!(md.contains("| From | To | Thread | Messages | Latest | Idle |"));
        assert!(md.contains("### Waiting requests (3, 1 ack expired)"));
        assert!(md.contains(
            "| ID | From | To | Thread | State | Ack | Attempts | Waiting | Recipient |"
        ));
        assert!(md.contains("`unacked (EXPIRED)`"));
    }

    #[test]
    fn waiting_only_snapshot_omits_conversations_section() {
        let snap = sample_snapshot(true);
        let rendered = format_activity_snapshot(&snap, RenderTarget::Terminal { color: false });
        assert!(!rendered.contains("Active conversations"));
        assert!(rendered.contains("Waiting requests (3, 1 ack expired)"));
        assert!(rendered.contains("1h 5m"));
    }
}
