//! Active-sessions table formatting and full example exchange preview rendering.

use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, CellAlignment, Color, Table};

use crate::core::model::{PeerSummary, RegisterMode};
use crate::util::ansi::strip_ansi;

use super::card::{CardRenderContext, MessageCard, format_badge, format_message_card};
use super::format::{DisplayFormat, RenderTarget, format_markdown_table_code_cell};
use super::format_registration_with_style;
use super::ir::{
    BadgeStyle, ColumnAlign, DisplayBadge, SessionsTable, SessionsTableRow, TableColumn,
};
use super::wrap::strip_ansi_and_backticks_width;

const SESSION_TABLE_COLUMNS: [TableColumn; 4] = [
    TableColumn {
        label: "Session",
        align: ColumnAlign::Left,
    },
    TableColumn {
        label: "Vendor",
        align: ColumnAlign::Left,
    },
    TableColumn {
        label: "Unread",
        align: ColumnAlign::Right,
    },
    TableColumn {
        label: "Workspace",
        align: ColumnAlign::Left,
    },
];

const SESSION_TABLE_CONVERSATION_COLUMN: TableColumn = TableColumn {
    label: "Conversation",
    align: ColumnAlign::Left,
};

/// Minimal borrowed fields needed to render a row in an active-sessions listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionRow<'a> {
    pub session_id: &'a str,
    pub vendor: &'a str,
    pub unread_count: usize,
    pub workspace: &'a str,
    pub conversation_id: Option<&'a str>,
}

impl<'a> From<&'a PeerSummary> for SessionRow<'a> {
    fn from(peer: &'a PeerSummary) -> Self {
        Self {
            session_id: peer.session_id.as_str(),
            vendor: peer.vendor.as_label(),
            unread_count: peer.unread_count,
            workspace: peer.workspace.as_str(),
            conversation_id: peer.conversation_id.as_deref(),
        }
    }
}

/// Builds a pure compact [`SessionsTable`] IR from active-session rows and [`DisplayFormat`].
pub fn build_sessions_table(rows: &[SessionRow<'_>], fmt: &DisplayFormat) -> SessionsTable {
    build_sessions_table_with_options(rows, fmt, false)
}

/// Builds a pure [`SessionsTable`] IR, optionally including the `Conversation` column when `verbose` is `true`.
pub fn build_sessions_table_with_options(
    rows: &[SessionRow<'_>],
    fmt: &DisplayFormat,
    verbose: bool,
) -> SessionsTable {
    let mut columns = SESSION_TABLE_COLUMNS.to_vec();
    if verbose {
        columns.push(SESSION_TABLE_CONVERSATION_COLUMN);
    }
    SessionsTable {
        prefix: fmt.sessions_prefix.clone(),
        count_badge: DisplayBadge {
            emoji: fmt.session_emoji.clone(),
            value: rows.len().to_string(),
            style: BadgeStyle::Code,
        },
        columns,
        rows: rows
            .iter()
            .map(|row| SessionsTableRow {
                session_id: row.session_id.to_owned(),
                vendor: row.vendor.to_owned(),
                unread_count: row.unread_count,
                workspace: row.workspace.to_owned(),
                conversation_id: row
                    .conversation_id
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(ToOwned::to_owned),
            })
            .collect(),
    }
}

/// Projects a [`SessionsTable`] IR into Markdown, plain text, or Unicode box-drawn terminal output.
pub fn render_table(table: &SessionsTable, fmt: &DisplayFormat, target: RenderTarget) -> String {
    let count_part = format_badge(&table.count_badge, fmt, target);
    let header = format!("{} {count_part}", table.prefix);
    if table.rows.is_empty() {
        return header;
    }

    match target {
        RenderTarget::Markdown => {
            let header_row = table
                .columns
                .iter()
                .map(|col| col.label)
                .collect::<Vec<_>>()
                .join(" | ");
            let align_row = table
                .columns
                .iter()
                .map(|col| match col.align {
                    ColumnAlign::Left => "---",
                    ColumnAlign::Right => "---:",
                })
                .collect::<Vec<_>>()
                .join(" | ");
            let include_conversation = table
                .columns
                .iter()
                .any(|col| col.label == SESSION_TABLE_CONVERSATION_COLUMN.label);
            let md_rows = table
                .rows
                .iter()
                .map(|row| {
                    let session = format_markdown_table_code_cell(&row.session_id);
                    let vendor = format_markdown_table_code_cell(&row.vendor);
                    let workspace = format_markdown_table_code_cell(&row.workspace);
                    if include_conversation {
                        let conversation = row
                            .conversation_id
                            .as_deref()
                            .map_or_else(|| "-".to_owned(), format_markdown_table_code_cell);
                        format!(
                            "| {session} | {vendor} | {} | {workspace} | {conversation} |",
                            row.unread_count
                        )
                    } else {
                        format!(
                            "| {session} | {vendor} | {} | {workspace} |",
                            row.unread_count
                        )
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("{header}\n\n| {header_row} |\n| {align_row} |\n{md_rows}")
        }
        RenderTarget::Plain | RenderTarget::Terminal { .. } => {
            let color = matches!(target, RenderTarget::Terminal { color: true });
            let rendered = build_comfy_sessions_table(table, color);
            format!("{header}\n\n{rendered}")
        }
    }
}

/// Formats active sessions using [`DisplayFormat`] and [`RenderTarget`].
pub fn format_sessions_with_style(
    rows: &[SessionRow<'_>],
    fmt: &DisplayFormat,
    target: RenderTarget,
) -> String {
    render_table(&build_sessions_table(rows, fmt), fmt, target)
}

/// Converts a [`ColumnAlign`] into a `comfy_table::CellAlignment`.
#[must_use]
pub const fn comfy_cell_alignment(align: ColumnAlign) -> CellAlignment {
    match align {
        ColumnAlign::Left => CellAlignment::Left,
        ColumnAlign::Right => CellAlignment::Right,
    }
}

fn header_cell(column: TableColumn, color: bool) -> Cell {
    let cell = Cell::new(column.label).set_alignment(comfy_cell_alignment(column.align));
    if color {
        cell.add_attribute(Attribute::Bold)
    } else {
        cell
    }
}

/// Builds a `comfy_table::Table` preconfigured with the shared `UTF8_FULL` preset,
/// deterministic non-TTY rendering, optional ANSI styling, and aligned bold headers.
#[must_use]
pub fn new_styled_table(columns: &[TableColumn], color: bool) -> Table {
    let mut table = Table::new();
    table.load_preset(UTF8_FULL).force_no_tty();
    if color {
        table.enforce_styling();
    }
    table.set_header(columns.iter().map(|&col| header_cell(col, color)));
    table
}

/// Renders an uncolored Unicode box-drawn table from typed column metadata and string rows.
#[must_use]
pub fn render_plain_comfy_table<R, S>(columns: &[TableColumn], rows: &[R]) -> String
where
    R: AsRef<[S]>,
    S: AsRef<str>,
{
    let mut table = new_styled_table(columns, false);
    for row in rows {
        table.add_row(row.as_ref().iter().enumerate().map(|(idx, text)| {
            let align = columns.get(idx).map_or(ColumnAlign::Left, |col| col.align);
            Cell::new(text.as_ref()).set_alignment(comfy_cell_alignment(align))
        }));
    }
    table.to_string()
}

fn build_comfy_sessions_table(ir: &SessionsTable, color: bool) -> Table {
    let mut table = new_styled_table(&ir.columns, color);
    let include_conversation = ir
        .columns
        .iter()
        .any(|col| col.label == SESSION_TABLE_CONVERSATION_COLUMN.label);
    for row in &ir.rows {
        let session_cell = if color {
            Cell::new(&row.session_id).fg(Color::Cyan)
        } else {
            Cell::new(strip_ansi(&row.session_id))
        };
        let vendor = if color {
            Cell::new(&row.vendor)
        } else {
            Cell::new(strip_ansi(&row.vendor))
        };
        let workspace = if color {
            Cell::new(&row.workspace)
        } else {
            Cell::new(strip_ansi(&row.workspace))
        };
        let mut cells = vec![
            session_cell,
            vendor,
            Cell::new(row.unread_count).set_alignment(CellAlignment::Right),
            workspace,
        ];
        if include_conversation {
            let conversation = row.conversation_id.as_deref().unwrap_or("-");
            cells.push(if color {
                Cell::new(conversation)
            } else {
                Cell::new(strip_ansi(conversation))
            });
        }
        table.add_row(cells);
    }
    table
}

/// Renders a complete, realistic multi-turn example exchange using `fmt` and `target`
/// with unknown terminal width (uses `fmt.rule_fallback_width`).
pub fn render_example_exchange(fmt: &DisplayFormat, target: RenderTarget) -> String {
    render_example_exchange_with_width(fmt, target, None)
}

/// Renders a complete, realistic multi-turn example exchange using `fmt`, `target`, and an
/// optional detected `terminal_width`.
pub fn render_example_exchange_with_width(
    fmt: &DisplayFormat,
    target: RenderTarget,
    terminal_width: Option<u16>,
) -> String {
    let ctx = CardRenderContext {
        fmt,
        target,
        terminal_width,
    };
    let section_title = |emoji: &str, title: &str| match target {
        RenderTarget::Markdown => format!("### {emoji} {title}"),
        RenderTarget::Terminal { color: true } => {
            let bar = "═".repeat(strip_ansi_and_backticks_width(&format!("{emoji} {title}")));
            format!("\x1b[1;35m{emoji} {title}\x1b[0m\n\x1b[2;35m{bar}\x1b[0m")
        }
        RenderTarget::Plain | RenderTarget::Terminal { color: false } => {
            let bar = "═".repeat(strip_ansi_and_backticks_width(&format!("{emoji} {title}")));
            format!("{emoji} {title}\n{bar}")
        }
    };
    let tool_line = |ts: &str, prefix: &str, action: &str, suffix: &str| match target {
        RenderTarget::Markdown => {
            if suffix.is_empty() {
                format!("● `[{ts}]` `{prefix} agentelegraph: {action}`")
            } else {
                format!("● `[{ts}]` `{prefix} agentelegraph: {action}` *{suffix}*")
            }
        }
        RenderTarget::Terminal { color: true } => {
            if suffix.is_empty() {
                format!("\x1b[32m●\x1b[0m \x1b[2m[{ts}]\x1b[0m {prefix} agentelegraph: {action}")
            } else {
                format!(
                    "\x1b[32m●\x1b[0m \x1b[2m[{ts}]\x1b[0m {prefix} agentelegraph: {action} \x1b[2m({suffix})\x1b[0m"
                )
            }
        }
        RenderTarget::Plain | RenderTarget::Terminal { color: false } => {
            if suffix.is_empty() {
                format!("● [{ts}] {prefix} agentelegraph: {action}")
            } else {
                format!("● [{ts}] {prefix} agentelegraph: {action} ({suffix})")
            }
        }
    };
    let stack = |lines: &[String]| match target {
        RenderTarget::Markdown => lines.join("  \n"),
        RenderTarget::Plain | RenderTarget::Terminal { .. } => lines.join("\n"),
    };
    let section_gap = match target {
        RenderTarget::Markdown => "\n\n---\n\n",
        RenderTarget::Plain | RenderTarget::Terminal { .. } => "\n\n\n",
    };

    let reg_listen =
        format_registration_with_style("agentelegraph", RegisterMode::Listen, fmt, target);
    let reg_ondemand =
        format_registration_with_style("agentelegraph", RegisterMode::OnDemand, fmt, target);
    let reg_sendonly =
        format_registration_with_style("agentelegraph", RegisterMode::SendOnly, fmt, target);

    let outbound_threaded = format_message_card(
        &MessageCard {
            prefix: &fmt.outbound_prefix,
            peer_session: "reviewer-agy",
            thread_id: Some("Round-trip check"),
            id: 12,
            sent_age: None,
            body: "Hey reviewer — live round-trip check from `agentelegraph`.\nLet me know once you see this and whether PR #42 is green.",
        },
        &ctx,
    );

    let inbound_threaded = format_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: "reviewer-agy",
            thread_id: Some("Round-trip check"),
            id: 13,
            sent_age: Some("just now"),
            body: "Received!\nPR #42 is green and ready to merge.",
        },
        &ctx,
    );

    let inbound_unthreaded = format_message_card(
        &MessageCard {
            prefix: &fmt.inbound_prefix,
            peer_session: "ops-agent",
            thread_id: None,
            id: 14,
            sent_age: Some("2m 15s ago"),
            body: "Switch complete — `agentelegraph` daemon restarted cleanly.",
        },
        &ctx,
    );

    let sessions = format_sessions_with_style(
        &[
            SessionRow {
                session_id: "agentelegraph",
                vendor: "antigravity",
                unread_count: 0,
                workspace: "agentelegraph",
                conversation_id: None,
            },
            SessionRow {
                session_id: "reviewer-agy",
                vendor: "antigravity",
                unread_count: 0,
                workspace: "api-service",
                conversation_id: None,
            },
            SessionRow {
                session_id: "ops-agent",
                vendor: "claude-code",
                unread_count: 1,
                workspace: "infra-config",
                conversation_id: None,
            },
        ],
        fmt,
        target,
    );

    [
        format!(
            "{}\n\n{}\n\n{}",
            section_title("🧭", "1. Registering & parking listener"),
            stack(&[
                tool_line(
                    "16:42:01",
                    &fmt.register_prefix,
                    "Registering \"agentelegraph\" (mode=\"listen\", vendor=\"antigravity\")",
                    ""
                ),
                tool_line(
                    "16:42:02",
                    &fmt.register_prefix,
                    "Listening as \"agentelegraph\"",
                    "running"
                ),
            ]),
            stack(&[reg_listen, reg_ondemand, reg_sendonly]),
        ),
        format!(
            "{}\n\n{}\n\n{outbound_threaded}",
            section_title("📝", "2. Sending a threaded message"),
            tool_line(
                "16:42:10",
                &fmt.outbound_prefix,
                "Sending to \"reviewer-agy\" (thread=\"Round-trip check\")",
                ""
            ),
        ),
        format!(
            "{}\n\n{}\n\n{inbound_threaded}",
            section_title("💬", "3. Receiving a threaded reply & re-parking"),
            stack(&[
                tool_line(
                    "16:42:14",
                    &fmt.inbound_prefix,
                    "Listening as \"agentelegraph\"",
                    "completed"
                ),
                tool_line(
                    "16:42:15",
                    &fmt.register_prefix,
                    "Listening as \"agentelegraph\"",
                    "running"
                ),
            ]),
        ),
        format!(
            "{}\n\n{inbound_unthreaded}",
            section_title("🔔", "4. Receiving an unthreaded message"),
        ),
        format!(
            "{}\n\n{}\n\n{sessions}",
            section_title("🗂️", "5. Querying active sessions"),
            tool_line(
                "16:42:30",
                &fmt.sessions_prefix,
                "Querying \"sessions\"",
                ""
            ),
        ),
    ]
    .join(section_gap)
}
