//! Pure table IR projection and terminal rendering for `agentelegraph query`.

use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, CellAlignment, Color, Table};

use agentelegraph::core::display::{ColumnAlign, TableColumn};
use agentelegraph::core::{
    AckState, DeliveryState, MessageQueryRow, QueryResponse, RecipientStatus, SessionQueryRow,
    SummaryBucket, ThreadSummaryRow, format_duration_seconds,
};

const BODY_PREVIEW_MAX_CHARS: usize = 60;

/// Semantic highlight tone for a table cell in [`QueryTableIr`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellTone {
    Default,
    Session,
    Good,
    Warn,
    Danger,
    Muted,
}

/// Single aligned and semantically tagged cell inside [`QueryTableIr`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledCell {
    pub text: String,
    pub align: ColumnAlign,
    pub tone: CellTone,
}

impl StyledCell {
    fn left(text: impl Into<String>, tone: CellTone) -> Self {
        Self {
            text: text.into(),
            align: ColumnAlign::Left,
            tone,
        }
    }

    fn right(text: impl Into<String>, tone: CellTone) -> Self {
        Self {
            text: text.into(),
            align: ColumnAlign::Right,
            tone,
        }
    }
}

/// Pure structured table intermediate representation for any [`QueryResponse`] view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTableIr {
    pub empty_message: &'static str,
    pub columns: Vec<TableColumn>,
    pub rows: Vec<Vec<StyledCell>>,
}

fn recipient_status_tone(status: RecipientStatus) -> CellTone {
    match status {
        RecipientStatus::Listening => CellTone::Good,
        RecipientStatus::Idle => CellTone::Warn,
        RecipientStatus::Stale => CellTone::Danger,
    }
}

fn delivery_state_tone(state: DeliveryState) -> CellTone {
    match state {
        DeliveryState::Pending => CellTone::Warn,
        DeliveryState::Delivered => CellTone::Good,
        DeliveryState::Revoked => CellTone::Muted,
    }
}

fn format_message_status_cell(row: &MessageQueryRow) -> (String, CellTone) {
    let recipient_label = row.recipient_status.map_or("-", RecipientStatus::as_str);
    let base_tone = row
        .recipient_status
        .map_or(CellTone::Default, recipient_status_tone);

    if row.ack_expired {
        return (
            format!("{recipient_label} / {} (EXPIRED)", row.ack_state.as_str()),
            CellTone::Danger,
        );
    }

    if row.require_ack || row.ack_state != AckState::Unacked {
        let tone = match row.ack_state {
            AckState::Failed => CellTone::Danger,
            AckState::Finished => CellTone::Good,
            AckState::Accepted | AckState::Started | AckState::Unacked => base_tone,
        };
        return (
            format!("{recipient_label} / {}", row.ack_state.as_str()),
            tone,
        );
    }

    (recipient_label.to_owned(), base_tone)
}

fn compact_body_preview(body: &str) -> String {
    let collapsed = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let prefix: String = chars.by_ref().take(BODY_PREVIEW_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn format_session_metadata_cell(metadata: &std::collections::BTreeMap<String, String>) -> String {
    if metadata.is_empty() {
        return "-".to_owned();
    }
    metadata
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn build_sessions_table_ir(rows: &[SessionQueryRow], verbose: bool) -> QueryTableIr {
    let include_metadata = verbose && rows.iter().any(|row| !row.metadata.is_empty());
    let mut columns = vec![
        TableColumn {
            label: "SESSION",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "STATUS",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "MODE",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "VENDOR",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "UNREAD",
            align: ColumnAlign::Right,
        },
        TableColumn {
            label: "WORKSPACE",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "DESCRIPTION",
            align: ColumnAlign::Left,
        },
    ];
    if verbose {
        columns.push(TableColumn {
            label: "CONVERSATION",
            align: ColumnAlign::Left,
        });
    }
    if include_metadata {
        columns.push(TableColumn {
            label: "METADATA",
            align: ColumnAlign::Left,
        });
    }

    let ir_rows = rows
        .iter()
        .map(|row| {
            let description = row
                .description
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .unwrap_or("-");
            let unread_tone = if row.unread_count > 0 {
                CellTone::Warn
            } else {
                CellTone::Default
            };
            let mut cells = vec![
                StyledCell::left(row.session_id.as_str(), CellTone::Session),
                StyledCell::left(row.status.as_str(), recipient_status_tone(row.status)),
                StyledCell::left(row.mode.as_str(), CellTone::Default),
                StyledCell::left(row.vendor.as_label(), CellTone::Default),
                StyledCell::right(row.unread_count.to_string(), unread_tone),
                StyledCell::left(&row.workspace, CellTone::Default),
                StyledCell::left(description, CellTone::Default),
            ];
            if verbose {
                let conversation = row
                    .conversation_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .unwrap_or("-");
                cells.push(StyledCell::left(conversation, CellTone::Default));
            }
            if include_metadata {
                cells.push(StyledCell::left(
                    format_session_metadata_cell(&row.metadata),
                    CellTone::Default,
                ));
            }
            cells
        })
        .collect();

    QueryTableIr {
        empty_message: "No matching sessions.",
        columns,
        rows: ir_rows,
    }
}

fn build_messages_table_ir(rows: &[MessageQueryRow]) -> QueryTableIr {
    let include_body_col = rows.iter().any(|row| row.body.is_some());
    let mut columns = vec![
        TableColumn {
            label: "ID",
            align: ColumnAlign::Right,
        },
        TableColumn {
            label: "STATE",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "FROM",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "TO",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "THREAD",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "AGE",
            align: ColumnAlign::Right,
        },
        TableColumn {
            label: "STATUS",
            align: ColumnAlign::Left,
        },
    ];
    if include_body_col {
        columns.push(TableColumn {
            label: "BODY",
            align: ColumnAlign::Left,
        });
    }

    let ir_rows = rows
        .iter()
        .map(|row| {
            let thread = row
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or("-");
            let (status_text, status_tone) = format_message_status_cell(row);
            let mut cells = vec![
                StyledCell::right(row.id.as_i64().to_string(), CellTone::Default),
                StyledCell::left(row.state.as_str(), delivery_state_tone(row.state)),
                StyledCell::left(row.from_session.as_str(), CellTone::Session),
                StyledCell::left(row.to_session.as_str(), CellTone::Session),
                StyledCell::left(thread, CellTone::Default),
                StyledCell::right(format_duration_seconds(row.age_seconds), CellTone::Default),
                StyledCell::left(status_text, status_tone),
            ];
            if include_body_col {
                let preview = row
                    .body
                    .as_deref()
                    .map(compact_body_preview)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "-".to_owned());
                cells.push(StyledCell::left(preview, CellTone::Default));
            }
            cells
        })
        .collect();

    QueryTableIr {
        empty_message: "No matching messages.",
        columns,
        rows: ir_rows,
    }
}

fn build_threads_table_ir(rows: &[ThreadSummaryRow]) -> QueryTableIr {
    let columns = vec![
        TableColumn {
            label: "THREAD",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "PARTICIPANTS",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "MESSAGES",
            align: ColumnAlign::Right,
        },
        TableColumn {
            label: "PENDING",
            align: ColumnAlign::Right,
        },
        TableColumn {
            label: "LATEST",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "IDLE",
            align: ColumnAlign::Right,
        },
    ];

    let ir_rows = rows
        .iter()
        .map(|row| {
            let thread = row
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or("(unthreaded)");
            let participants = row
                .participants
                .iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let pending_tone = if row.pending_count > 0 {
                CellTone::Warn
            } else {
                CellTone::Default
            };
            let (latest_text, latest_tone) = if row.ack_expired_count > 0 {
                (
                    format!(
                        "{} ({} ack expired)",
                        row.latest_state.as_str(),
                        row.ack_expired_count
                    ),
                    CellTone::Danger,
                )
            } else {
                (
                    row.latest_state.as_str().to_owned(),
                    delivery_state_tone(row.latest_state),
                )
            };
            vec![
                StyledCell::left(thread, CellTone::Default),
                StyledCell::left(participants, CellTone::Session),
                StyledCell::right(row.message_count.to_string(), CellTone::Default),
                StyledCell::right(row.pending_count.to_string(), pending_tone),
                StyledCell::left(latest_text, latest_tone),
                StyledCell::right(format_duration_seconds(row.idle_seconds), CellTone::Default),
            ]
        })
        .collect();

    QueryTableIr {
        empty_message: "No matching threads.",
        columns,
        rows: ir_rows,
    }
}

fn build_summary_table_ir(buckets: &[SummaryBucket]) -> QueryTableIr {
    let columns = vec![
        TableColumn {
            label: "KEY",
            align: ColumnAlign::Left,
        },
        TableColumn {
            label: "COUNT",
            align: ColumnAlign::Right,
        },
    ];

    let ir_rows = buckets
        .iter()
        .map(|bucket| {
            vec![
                StyledCell::left(&bucket.key, CellTone::Session),
                StyledCell::right(bucket.count.to_string(), CellTone::Default),
            ]
        })
        .collect();

    QueryTableIr {
        empty_message: "No matching summary buckets.",
        columns,
        rows: ir_rows,
    }
}

/// Projects any [`QueryResponse`] into a pure [`QueryTableIr`], exposing extended session
/// columns (`CONVERSATION` and optional `METADATA`) when `verbose` is `true`.
#[must_use]
pub fn build_query_table(response: &QueryResponse, verbose: bool) -> QueryTableIr {
    match response {
        QueryResponse::Sessions(rows) => build_sessions_table_ir(rows, verbose),
        QueryResponse::Messages(rows) => build_messages_table_ir(rows),
        QueryResponse::Threads(rows) => build_threads_table_ir(rows),
        QueryResponse::Summary(buckets) => build_summary_table_ir(buckets),
    }
}

fn cell_alignment(align: ColumnAlign) -> CellAlignment {
    match align {
        ColumnAlign::Left => CellAlignment::Left,
        ColumnAlign::Right => CellAlignment::Right,
    }
}

fn style_comfy_cell(cell: &StyledCell, color: bool) -> Cell {
    let styled = Cell::new(&cell.text).set_alignment(cell_alignment(cell.align));
    if !color {
        return styled;
    }
    match cell.tone {
        CellTone::Default => styled,
        CellTone::Session => styled.fg(Color::Cyan),
        CellTone::Good => styled.fg(Color::Green),
        CellTone::Warn => styled.fg(Color::Yellow),
        CellTone::Danger => styled.fg(Color::Red).add_attribute(Attribute::Bold),
        CellTone::Muted => styled.fg(Color::DarkGrey),
    }
}

/// Renders a [`QueryTableIr`] as an aligned Unicode box-drawn terminal table (or its empty message).
#[must_use]
pub fn render_query_table(ir: &QueryTableIr, color: bool) -> String {
    if ir.rows.is_empty() {
        return ir.empty_message.to_owned();
    }

    let mut table = Table::new();
    table.load_preset(UTF8_FULL).force_no_tty();
    if color {
        table.enforce_styling();
    }

    table.set_header(ir.columns.iter().map(|col| {
        let header = Cell::new(col.label).set_alignment(cell_alignment(col.align));
        if color {
            header.add_attribute(Attribute::Bold)
        } else {
            header
        }
    }));

    for row in &ir.rows {
        table.add_row(row.iter().map(|cell| style_comfy_cell(cell, color)));
    }

    table.to_string()
}
