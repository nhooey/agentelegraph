//! Uniform `agentelegraph query` and `agentelegraph unread` CLI subcommands over `POST /query`.
//!
//! Pure core functions handle flag-to-[`Query`] translation, duration/timestamp parsing, and
//! structured table IR projection across all four [`QueryView`] variants; [`run`] is a thin
//! async HTTP shell around [`BrokerClient::query`] / [`BrokerClient::query_with_auth`].

use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

use comfy_table::presets::UTF8_FULL;
use comfy_table::{Attribute, Cell, CellAlignment, Color, Table};

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::display::{ColumnAlign, TableColumn};
use agentelegraph::core::{
    AckState, ClientVendor, CommandEnvelope, DeliveryState, DisplayFormat, MessageFilter,
    MessageId, MessageQueryRow, Query, QueryResponse, QuerySort, QueryView, RecipientStatus,
    RegisterMode, SessionQueryRow, SessionSelector, SummaryBucket, SummaryGroupBy,
    ThreadSummaryRow, TimestampMs, append_awareness_footer, format_humantime_ms,
};

use super::credentials::resolve_credentials_from_env;

const BODY_PREVIEW_MAX_CHARS: usize = 60;

/// Parsed arguments for `agentelegraph query` (and shorthand aliases like `unread`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryCliArgs {
    pub view: QueryView,
    pub from: Option<String>,
    pub to: Option<String>,
    pub peer: Option<String>,
    pub thread: Option<String>,
    pub since_id: Option<i64>,
    pub session: Option<String>,
    pub conversation_id: Option<String>,
    pub vendor: Vec<String>,
    pub workspace: Option<String>,
    pub mode: Vec<RegisterMode>,
    pub state: Vec<DeliveryState>,
    pub status: Vec<RecipientStatus>,
    pub sender_status: Vec<RecipientStatus>,
    pub ack_state: Vec<AckState>,
    pub ack_expired: Option<bool>,
    pub min_age: Option<String>,
    pub max_age: Option<String>,
    pub created_after: Option<String>,
    pub created_before: Option<String>,
    pub last_seen_within: Option<String>,
    pub exclude_self: bool,
    pub exclude_sessions: Vec<String>,
    pub group_by: Option<SummaryGroupBy>,
    pub sort: Option<QuerySort>,
    pub limit: Option<usize>,
    pub no_body: bool,
    pub session_id: Option<String>,
    pub session_secret: Option<String>,
    pub verbose: bool,
    pub json: bool,
}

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

/// Parses a human duration (`30s`, `5m`, `1h 30m`) or plain whole-second integer (`30`) into seconds.
pub fn parse_duration_seconds(raw: &str, flag: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("invalid {flag}: duration cannot be empty"));
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed
            .parse::<u64>()
            .map_err(|_| format!("invalid {flag} \"{raw}\": duration is out of range"));
    }
    let duration = humantime::parse_duration(trimmed).map_err(|err| {
        format!("invalid {flag} \"{raw}\": {err} (expected seconds or duration like 30s, 5m, 1h)")
    })?;
    if duration.subsec_nanos() != 0 {
        return Err(format!(
            "invalid {flag} \"{raw}\": duration must be whole seconds (e.g. 30, 30s, 5m, 1h)"
        ));
    }
    Ok(duration.as_secs())
}

/// Parses an RFC 3339 timestamp (`2026-01-01T00:00:00Z`) or Unix millisecond integer into [`TimestampMs`].
pub fn parse_timestamp_ms(raw: &str, flag: &str) -> Result<TimestampMs, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("invalid {flag}: timestamp cannot be empty"));
    }
    if let Ok(ms) = trimmed.parse::<i64>() {
        return TimestampMs::new(ms).map_err(|err| format!("invalid {flag} \"{raw}\": {err}"));
    }
    let dt = chrono::DateTime::parse_from_rfc3339(trimmed).map_err(|_| {
        format!(
            "invalid {flag} \"{raw}\": expected RFC 3339 timestamp (e.g. 2026-01-01T00:00:00Z) or Unix milliseconds"
        )
    })?;
    TimestampMs::new(dt.timestamp_millis())
        .map_err(|err| format!("invalid {flag} \"{raw}\": {err}"))
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Translates parsed CLI query flags into a validated domain [`Query`].
pub fn build_query(args: &QueryCliArgs) -> Result<Query, String> {
    let status_targets_sessions = match args.view {
        QueryView::Sessions => true,
        QueryView::Messages | QueryView::Threads => false,
        QueryView::Summary => matches!(
            args.group_by.unwrap_or(SummaryGroupBy::CountsByState),
            SummaryGroupBy::CountsByVendor
        ),
    };

    let parsed_vendors: Vec<ClientVendor> = args
        .vendor
        .iter()
        .map(|raw| ClientVendor::parse(raw).map_err(|err| format!("invalid --vendor: {err}")))
        .collect::<Result<Vec<_>, _>>()?;

    let last_seen_within_seconds = args
        .last_seen_within
        .as_deref()
        .map(|raw| parse_duration_seconds(raw, "--last-seen-within"))
        .transpose()?;

    let exclude_sessions: Vec<String> = args
        .exclude_sessions
        .iter()
        .filter_map(|raw| non_empty_trimmed(Some(raw)))
        .collect();

    let session_selector = SessionSelector {
        session_id: non_empty_trimmed(args.session.as_deref()),
        conversation_id: non_empty_trimmed(args.conversation_id.as_deref()),
        vendor: parsed_vendors,
        workspace: non_empty_trimmed(args.workspace.as_deref()),
        mode: args.mode.clone(),
        status: if status_targets_sessions {
            args.status.clone()
        } else {
            Vec::new()
        },
        exclude_self: args.exclude_self.then_some(true),
        exclude_sessions,
        ttl_seconds: None,
        last_seen_within_seconds,
    };

    let min_age_seconds = args
        .min_age
        .as_deref()
        .map(|raw| parse_duration_seconds(raw, "--min-age"))
        .transpose()?;
    let max_age_seconds = args
        .max_age
        .as_deref()
        .map(|raw| parse_duration_seconds(raw, "--max-age"))
        .transpose()?;
    let created_after_ms = args
        .created_after
        .as_deref()
        .map(|raw| parse_timestamp_ms(raw, "--created-after"))
        .transpose()?;
    let created_before_ms = args
        .created_before
        .as_deref()
        .map(|raw| parse_timestamp_ms(raw, "--created-before"))
        .transpose()?;

    let since_id = args
        .since_id
        .map(|raw| MessageId::new(raw).map_err(|err| format!("invalid --since-id: {err}")))
        .transpose()?;

    let message_filter = MessageFilter {
        from_session: non_empty_trimmed(args.from.as_deref()),
        to_session: non_empty_trimmed(args.to.as_deref()),
        peer: non_empty_trimmed(args.peer.as_deref()),
        thread_id: non_empty_trimmed(args.thread.as_deref()),
        since_id,
        state: args.state.clone(),
        created_after_ms,
        created_before_ms,
        delivered_after_ms: None,
        delivered_before_ms: None,
        min_age_seconds,
        max_age_seconds,
        sender_status: args.sender_status.clone(),
        recipient_status: if status_targets_sessions {
            Vec::new()
        } else {
            args.status.clone()
        },
        ack_state: args.ack_state.clone(),
        ack_expired: args.ack_expired,
    };

    let sessions = (session_selector != SessionSelector::default()).then_some(session_selector);
    let messages = (message_filter != MessageFilter::default()).then_some(message_filter);

    let query = Query {
        view: args.view,
        sessions,
        messages,
        group_by: args.group_by,
        sort: args.sort,
        limit: args.limit,
        include_body: !args.no_body,
    };
    query.validate().map_err(|err| err.to_string())?;
    Ok(query)
}

fn format_age_seconds(seconds: u64) -> String {
    if seconds == 0 {
        "0s".to_owned()
    } else {
        format_humantime_ms(seconds.saturating_mul(1_000))
    }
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
                StyledCell::right(format_age_seconds(row.age_seconds), CellTone::Default),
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
                StyledCell::right(format_age_seconds(row.idle_seconds), CellTone::Default),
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

/// Formats a [`CommandEnvelope<QueryResponse>`] as an aligned terminal table with optional
/// piggybacked caller awareness footer, exposing extended session columns when `verbose` is `true`.
#[must_use]
pub fn format_query_envelope(
    envelope: &CommandEnvelope<QueryResponse>,
    display: &DisplayFormat,
    color: bool,
    verbose: bool,
) -> String {
    let table = render_query_table(&build_query_table(&envelope.data, verbose), color);
    append_awareness_footer(&table, envelope.caller_awareness.as_ref(), display)
}

/// Formats a [`CommandEnvelope<QueryResponse>`] as pretty-printed JSON.
pub fn format_query_json(
    envelope: &CommandEnvelope<QueryResponse>,
) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(envelope)
}

fn detect_table_color() -> bool {
    let is_tty = std::io::stdout().is_terminal();
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    is_tty && !no_color
}

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    args: &QueryCliArgs,
) -> ExitCode {
    let query = match build_query(args) {
        Ok(query) => query,
        Err(err) => {
            eprintln!("query error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let effective = match load_from_environment(config_path, flags) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let bind_addr = match effective.config.bind_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let client = match BrokerClient::from_socket_addr(bind_addr, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let explicit_auth = args.session_id.is_some() || args.session_secret.is_some();
    let requires_auth = query.effective_include_body();
    let wants_caller = requires_auth || explicit_auth || args.exclude_self;
    let creds =
        resolve_credentials_from_env(args.session_id.as_deref(), args.session_secret.as_deref());

    let resp = if explicit_auth || requires_auth {
        client
            .query_with_auth(
                &query,
                creds.session_id.as_deref(),
                creds.session_secret.as_deref(),
            )
            .await
    } else if creds.session_id.is_some() && creds.session_secret.is_some() {
        match client
            .query_with_auth(
                &query,
                creds.session_id.as_deref(),
                creds.session_secret.as_deref(),
            )
            .await
        {
            Ok(resp) if !wants_caller && matches!(resp.status_code, 401 | 403) => {
                // Ambient harness credentials may belong to another broker instance; fall back
                // cleanly to an unauthenticated metadata query when caller identity was optional.
                client.query(&query).await
            }
            other => other,
        }
    } else {
        client.query(&query).await
    };

    let resp = match resp {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!("{err}");
            if err.is_connectivity_error() {
                eprintln!(
                    "hint: start the broker with `agentelegraph serve` (or pass --host/--port)"
                );
            }
            return ExitCode::FAILURE;
        }
    };

    let success = resp.is_success();
    match (args.json, &resp.body) {
        (true, Ok(payload)) => match format_query_json(payload) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("query error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("query error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            let color = detect_table_color();
            println!(
                "{}",
                format_query_envelope(payload, &effective.config.display, color, args.verbose,)
            );
        }
        (false, Err(api_err)) => {
            eprintln!("query error (HTTP {}): {}", resp.status_code, api_err.error);
            if requires_auth && matches!(resp.status_code, 401 | 403) {
                eprintln!(
                    "hint: pass --no-body for metadata-only queries, or pass --session-id and --session-secret"
                );
            }
        }
    }

    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use agentelegraph::core::{
        CallerAwareness, Harness, MessageId, PendingOutboundSummary, SessionId,
    };

    use super::*;

    fn sid(raw: &str) -> SessionId {
        SessionId::parse(raw).unwrap()
    }

    fn mid(id: i64) -> MessageId {
        MessageId::new(id).unwrap()
    }

    fn ts(ms: i64) -> TimestampMs {
        TimestampMs::new(ms).unwrap()
    }

    fn shipped_display() -> DisplayFormat {
        agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display
    }

    #[test]
    fn parse_duration_seconds_accepts_plain_seconds_and_humantime_and_rejects_invalid() {
        assert_eq!(parse_duration_seconds("0", "--min-age").unwrap(), 0);
        assert_eq!(parse_duration_seconds("30", "--min-age").unwrap(), 30);
        assert_eq!(parse_duration_seconds("30s", "--min-age").unwrap(), 30);
        assert_eq!(parse_duration_seconds("5m", "--min-age").unwrap(), 300);
        assert_eq!(
            parse_duration_seconds("1h 30m", "--last-seen-within").unwrap(),
            5_400
        );

        assert!(parse_duration_seconds("", "--min-age").is_err());
        assert!(parse_duration_seconds("500ms", "--min-age").is_err());
        assert!(parse_duration_seconds("bogus", "--min-age").is_err());
    }

    #[test]
    fn parse_timestamp_ms_accepts_unix_ms_and_rfc3339_and_rejects_invalid() {
        assert_eq!(
            parse_timestamp_ms("1700000000000", "--created-after").unwrap(),
            ts(1_700_000_000_000)
        );
        assert_eq!(
            parse_timestamp_ms("2026-01-01T00:00:00Z", "--created-after").unwrap(),
            ts(1_767_225_600_000)
        );
        assert_eq!(
            parse_timestamp_ms("2026-01-01T01:00:00+01:00", "--created-before").unwrap(),
            ts(1_767_225_600_000)
        );

        assert!(parse_timestamp_ms("", "--created-after").is_err());
        assert!(parse_timestamp_ms("-1", "--created-after").is_err());
        assert!(parse_timestamp_ms("not-a-timestamp", "--created-after").is_err());
    }

    #[test]
    fn build_query_maps_all_session_and_message_flags_and_validates_bounds() {
        let session_query = build_query(&QueryCliArgs {
            view: QueryView::Sessions,
            session: Some("agy-*".to_owned()),
            conversation_id: Some("  conv-abc-*  ".to_owned()),
            vendor: vec!["antigravity".to_owned(), "custom-bot".to_owned()],
            workspace: Some("*/agentelegraph".to_owned()),
            mode: vec![RegisterMode::Listen, RegisterMode::OnDemand],
            status: vec![RecipientStatus::Listening, RecipientStatus::Idle],
            last_seen_within: Some("5m".to_owned()),
            exclude_self: true,
            exclude_sessions: vec!["me".to_owned()],
            sort: Some(QuerySort::LastSeenDesc),
            limit: Some(25),
            ..QueryCliArgs::default()
        })
        .unwrap();

        assert_eq!(session_query.view, QueryView::Sessions);
        assert!(session_query.messages.is_none());
        assert_eq!(session_query.sort, Some(QuerySort::LastSeenDesc));
        assert_eq!(session_query.limit, Some(25));
        let sel = session_query.sessions.unwrap();
        assert_eq!(sel.session_id.as_deref(), Some("agy-*"));
        assert_eq!(sel.conversation_id.as_deref(), Some("conv-abc-*"));
        assert_eq!(
            sel.vendor,
            vec![
                ClientVendor::Known(Harness::Antigravity),
                ClientVendor::Other("custom-bot".to_owned()),
            ]
        );
        assert_eq!(sel.workspace.as_deref(), Some("*/agentelegraph"));
        assert_eq!(sel.mode, vec![RegisterMode::Listen, RegisterMode::OnDemand]);
        assert_eq!(
            sel.status,
            vec![RecipientStatus::Listening, RecipientStatus::Idle]
        );
        assert_eq!(sel.last_seen_within_seconds, Some(300));
        assert_eq!(sel.exclude_self, Some(true));
        assert_eq!(sel.exclude_sessions, vec!["me".to_owned()]);

        let msg_query = build_query(&QueryCliArgs {
            view: QueryView::Messages,
            from: Some("hank".to_owned()),
            to: Some("agnes*".to_owned()),
            thread: Some("Deploy*".to_owned()),
            state: vec![DeliveryState::Pending],
            status: vec![RecipientStatus::Idle, RecipientStatus::Stale],
            sender_status: vec![RecipientStatus::Listening],
            ack_state: vec![AckState::Unacked, AckState::Started],
            ack_expired: Some(true),
            min_age: Some("30s".to_owned()),
            max_age: Some("1h".to_owned()),
            created_after: Some("2026-01-01T00:00:00Z".to_owned()),
            created_before: Some("2026-01-02T00:00:00Z".to_owned()),
            sort: Some(QuerySort::AgeDesc),
            limit: Some(50),
            no_body: true,
            ..QueryCliArgs::default()
        })
        .unwrap();

        assert_eq!(msg_query.view, QueryView::Messages);
        assert!(!msg_query.include_body);
        assert!(msg_query.sessions.is_none());
        let filter = msg_query.messages.unwrap();
        assert_eq!(filter.from_session.as_deref(), Some("hank"));
        assert_eq!(filter.to_session.as_deref(), Some("agnes*"));
        assert_eq!(filter.thread_id.as_deref(), Some("Deploy*"));
        assert_eq!(filter.state, vec![DeliveryState::Pending]);
        assert_eq!(
            filter.recipient_status,
            vec![RecipientStatus::Idle, RecipientStatus::Stale]
        );
        assert_eq!(filter.sender_status, vec![RecipientStatus::Listening]);
        assert_eq!(filter.ack_state, vec![AckState::Unacked, AckState::Started]);
        assert_eq!(filter.ack_expired, Some(true));
        assert_eq!(filter.min_age_seconds, Some(30));
        assert_eq!(filter.max_age_seconds, Some(3_600));
        assert_eq!(filter.created_after_ms, Some(ts(1_767_225_600_000)));
        assert_eq!(filter.created_before_ms, Some(ts(1_767_312_000_000)));

        // Summary routes --status to sessions for counts_by_vendor, and to messages otherwise.
        let vendor_summary = build_query(&QueryCliArgs {
            view: QueryView::Summary,
            group_by: Some(SummaryGroupBy::CountsByVendor),
            status: vec![RecipientStatus::Listening],
            ..QueryCliArgs::default()
        })
        .unwrap();
        assert_eq!(
            vendor_summary.sessions.unwrap().status,
            vec![RecipientStatus::Listening]
        );
        assert!(vendor_summary.messages.is_none());

        let state_summary = build_query(&QueryCliArgs {
            view: QueryView::Summary,
            group_by: Some(SummaryGroupBy::UnreadByRecipient),
            status: vec![RecipientStatus::Stale],
            ..QueryCliArgs::default()
        })
        .unwrap();
        assert!(state_summary.sessions.is_none());
        assert_eq!(
            state_summary.messages.unwrap().recipient_status,
            vec![RecipientStatus::Stale]
        );

        // Domain validation failures surface cleanly before any network call.
        assert!(
            build_query(&QueryCliArgs {
                view: QueryView::Sessions,
                group_by: Some(SummaryGroupBy::CountsByState),
                ..QueryCliArgs::default()
            })
            .is_err()
        );
        assert!(
            build_query(&QueryCliArgs {
                view: QueryView::Messages,
                min_age: Some("10m".to_owned()),
                max_age: Some("5m".to_owned()),
                ..QueryCliArgs::default()
            })
            .is_err()
        );
        assert!(
            build_query(&QueryCliArgs {
                view: QueryView::Sessions,
                limit: Some(0),
                ..QueryCliArgs::default()
            })
            .is_err()
        );
    }

    #[test]
    fn build_query_table_handles_empty_states_for_all_four_views() {
        let cases = [
            (QueryResponse::Sessions(Vec::new()), "No matching sessions."),
            (QueryResponse::Messages(Vec::new()), "No matching messages."),
            (QueryResponse::Threads(Vec::new()), "No matching threads."),
            (
                QueryResponse::Summary(Vec::new()),
                "No matching summary buckets.",
            ),
        ];
        for (response, expected_msg) in cases {
            let ir = build_query_table(&response, false);
            assert!(ir.rows.is_empty());
            assert_eq!(ir.empty_message, expected_msg);
            assert_eq!(render_query_table(&ir, false), expected_msg);
        }
    }

    #[test]
    fn build_query_table_projects_sessions_messages_threads_and_summary_ir() {
        // 1. Sessions
        let sessions_ir = build_query_table(
            &QueryResponse::Sessions(vec![
                SessionQueryRow {
                    session_id: sid("agy-main"),
                    vendor: ClientVendor::Known(Harness::Antigravity),
                    workspace: "/repo/agentelegraph".to_owned(),
                    description: Some("broker work".to_owned()),
                    conversation_id: None,
                    metadata: std::collections::BTreeMap::new(),
                    supports_claude_channel: false,
                    mode: RegisterMode::Listen,
                    status: RecipientStatus::Listening,
                    registered_at: ts(1_000),
                    last_seen_at: ts(2_000),
                    unread_count: 2,
                },
                SessionQueryRow {
                    session_id: sid("codex-idle"),
                    vendor: ClientVendor::Known(Harness::Codex),
                    workspace: "/repo/api".to_owned(),
                    description: Some("   ".to_owned()),
                    conversation_id: None,
                    metadata: std::collections::BTreeMap::new(),
                    supports_claude_channel: false,
                    mode: RegisterMode::OnDemand,
                    status: RecipientStatus::Idle,
                    registered_at: ts(1_000),
                    last_seen_at: ts(1_500),
                    unread_count: 0,
                },
            ]),
            false,
        );
        assert_eq!(
            sessions_ir
                .columns
                .iter()
                .map(|c| c.label)
                .collect::<Vec<_>>(),
            vec![
                "SESSION",
                "STATUS",
                "MODE",
                "VENDOR",
                "UNREAD",
                "WORKSPACE",
                "DESCRIPTION"
            ]
        );
        assert_eq!(sessions_ir.rows[0][0].text, "agy-main");
        assert_eq!(sessions_ir.rows[0][1].text, "listening");
        assert_eq!(sessions_ir.rows[0][1].tone, CellTone::Good);
        assert_eq!(sessions_ir.rows[0][2].text, "listen");
        assert_eq!(sessions_ir.rows[0][4].text, "2");
        assert_eq!(sessions_ir.rows[0][4].tone, CellTone::Warn);
        assert_eq!(sessions_ir.rows[0][6].text, "broker work");
        assert_eq!(sessions_ir.rows[1][1].tone, CellTone::Warn);
        assert_eq!(sessions_ir.rows[1][6].text, "-");

        // 2. Messages (metadata-only omits BODY; body-populated adds BODY preview and ack status)
        let meta_row = MessageQueryRow {
            id: mid(42),
            from_session: sid("hank"),
            to_session: sid("agnes"),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: None,
            metadata: BTreeMap::new(),
            state: DeliveryState::Pending,
            created_at: ts(1_000),
            delivered_at: None,
            revoked_at: None,
            age_seconds: 125,
            sender_status: Some(RecipientStatus::Listening),
            recipient_status: Some(RecipientStatus::Stale),
            ack_state: AckState::Unacked,
            ack_updated_at_ms: None,
            ack_note: None,
            require_ack: true,
            ack_timeout_seconds: Some(60),
            ack_deadline_at_ms: Some(ts(61_000)),
            delivery_attempts: 1,
            ack_expired: true,
            unread_alert_at: None,
            unread_alert_sent_at: None,
        };
        let meta_ir = build_query_table(&QueryResponse::Messages(vec![meta_row.clone()]), false);
        assert_eq!(
            meta_ir.columns.iter().map(|c| c.label).collect::<Vec<_>>(),
            vec!["ID", "STATE", "FROM", "TO", "THREAD", "AGE", "STATUS"]
        );
        assert_eq!(meta_ir.rows[0][0].text, "42");
        assert_eq!(meta_ir.rows[0][1].text, "pending");
        assert_eq!(meta_ir.rows[0][5].text, "2m 5s");
        assert_eq!(meta_ir.rows[0][6].text, "stale / unacked (EXPIRED)");
        assert_eq!(meta_ir.rows[0][6].tone, CellTone::Danger);

        let body_row = MessageQueryRow {
            body: Some("line one\nline two with a very long body payload that exceeds sixty visible characters cleanly".to_owned()),
            ack_expired: false,
            ack_state: AckState::Started,
            recipient_status: Some(RecipientStatus::Listening),
            ..meta_row
        };
        let body_ir = build_query_table(&QueryResponse::Messages(vec![body_row]), false);
        assert_eq!(body_ir.columns.last().unwrap().label, "BODY");
        assert_eq!(body_ir.rows[0][6].text, "listening / started");
        assert!(body_ir.rows[0][7].text.starts_with("line one line two"));
        assert!(body_ir.rows[0][7].text.ends_with('…'));

        // 3. Threads
        let threads_ir = build_query_table(
            &QueryResponse::Threads(vec![
                ThreadSummaryRow {
                    thread_id: Some("Release".to_owned()),
                    participants: vec![sid("agnes"), sid("hank")],
                    message_count: 4,
                    pending_count: 1,
                    delivered_count: 3,
                    revoked_count: 0,
                    ack_expired_count: 1,
                    latest_message_id: mid(9),
                    latest_from_session: sid("hank"),
                    latest_to_session: sid("agnes"),
                    latest_state: DeliveryState::Pending,
                    latest_ack_state: AckState::Unacked,
                    first_activity_at: ts(1_000),
                    last_activity_at: ts(5_000),
                    idle_seconds: 90,
                },
                ThreadSummaryRow {
                    thread_id: None,
                    participants: vec![sid("ops"), sid("hank")],
                    message_count: 2,
                    pending_count: 0,
                    delivered_count: 2,
                    revoked_count: 0,
                    ack_expired_count: 0,
                    latest_message_id: mid(10),
                    latest_from_session: sid("ops"),
                    latest_to_session: sid("hank"),
                    latest_state: DeliveryState::Delivered,
                    latest_ack_state: AckState::Finished,
                    first_activity_at: ts(2_000),
                    last_activity_at: ts(6_000),
                    idle_seconds: 0,
                },
            ]),
            false,
        );
        assert_eq!(threads_ir.rows[0][0].text, "Release");
        assert_eq!(threads_ir.rows[0][1].text, "agnes, hank");
        assert_eq!(threads_ir.rows[0][3].text, "1");
        assert_eq!(threads_ir.rows[0][4].text, "pending (1 ack expired)");
        assert_eq!(threads_ir.rows[0][4].tone, CellTone::Danger);
        assert_eq!(threads_ir.rows[0][5].text, "1m 30s");
        assert_eq!(threads_ir.rows[1][0].text, "(unthreaded)");
        assert_eq!(threads_ir.rows[1][5].text, "0s");

        // 4. Summary
        let summary_ir = build_query_table(
            &QueryResponse::Summary(vec![
                SummaryBucket {
                    key: "pending".to_owned(),
                    count: 3,
                },
                SummaryBucket {
                    key: "delivered".to_owned(),
                    count: 11,
                },
            ]),
            false,
        );
        assert_eq!(summary_ir.columns[0].label, "KEY");
        assert_eq!(summary_ir.columns[1].label, "COUNT");
        assert_eq!(summary_ir.rows[0][0].text, "pending");
        assert_eq!(summary_ir.rows[0][1].text, "3");
    }

    #[test]
    fn format_query_envelope_renders_table_awareness_footer_and_pretty_json() {
        let display = shipped_display();
        let response = QueryResponse::Summary(vec![SummaryBucket {
            key: "pending".to_owned(),
            count: 2,
        }]);
        let awareness = CallerAwareness {
            pending_outbound: vec![PendingOutboundSummary {
                message_id: mid(7),
                to_session: sid("peer-a"),
                thread_id: Some("Check".to_owned()),
                age_seconds: 42,
                recipient_status: RecipientStatus::Idle,
                unread_alert_in_seconds: None,
            }],
            pending_outbound_total: 1,
            pending_inbound_count: 2,
        };
        let envelope = CommandEnvelope::with_awareness(response, Some(awareness));

        let plain = format_query_envelope(&envelope, &display, false, false);
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains('┌'));
        assert!(plain.contains("KEY"));
        assert!(plain.contains("pending"));
        assert!(plain.contains("⏳ Unread outbound (1)"));
        assert!(plain.contains("📬 2 unread inbound waiting"));

        let colored = format_query_envelope(&envelope, &display, true, false);
        assert!(colored.contains('\x1b'));

        let json_out = format_query_json(&envelope).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(parsed["view"], "summary");
        assert_eq!(parsed["items"][0]["key"], "pending");
        assert_eq!(parsed["items"][0]["count"], 2);
        assert_eq!(parsed["caller_awareness"]["pending_inbound_count"], 2);
    }

    #[test]
    fn sessions_table_ir_keeps_default_compact_and_surfaces_conversation_and_metadata_when_verbose()
    {
        let rows = vec![
            SessionQueryRow {
                session_id: sid("agy-main"),
                vendor: ClientVendor::Known(Harness::Antigravity),
                workspace: "/repo/agentelegraph".to_owned(),
                description: Some("broker work".to_owned()),
                conversation_id: Some("de56e7bd-6214-466f-809d-acc370b21fc8".to_owned()),
                metadata: BTreeMap::from([
                    ("pane".to_owned(), "surface-1".to_owned()),
                    ("role".to_owned(), "worker".to_owned()),
                ]),
                supports_claude_channel: false,
                mode: RegisterMode::Listen,
                status: RecipientStatus::Listening,
                registered_at: ts(1_000),
                last_seen_at: ts(2_000),
                unread_count: 0,
            },
            SessionQueryRow {
                session_id: sid("codex-plain"),
                vendor: ClientVendor::Known(Harness::Codex),
                workspace: "/repo/api".to_owned(),
                description: None,
                conversation_id: None,
                metadata: BTreeMap::new(),
                supports_claude_channel: false,
                mode: RegisterMode::OnDemand,
                status: RecipientStatus::Idle,
                registered_at: ts(1_000),
                last_seen_at: ts(1_500),
                unread_count: 1,
            },
        ];
        let response = QueryResponse::Sessions(rows.clone());

        // Compact mode omits CONVERSATION and METADATA so narrow terminals do not wrap long IDs.
        let compact_ir = build_query_table(&response, false);
        assert_eq!(
            compact_ir
                .columns
                .iter()
                .map(|c| c.label)
                .collect::<Vec<_>>(),
            vec![
                "SESSION",
                "STATUS",
                "MODE",
                "VENDOR",
                "UNREAD",
                "WORKSPACE",
                "DESCRIPTION"
            ]
        );
        assert_eq!(compact_ir.rows[0].len(), 7);
        let compact_rendered = render_query_table(&compact_ir, false);
        assert!(!compact_rendered.contains("de56e7bd-6214-466f-809d-acc370b21fc8"));

        // Verbose mode exposes CONVERSATION and (when any row carries metadata) METADATA.
        let verbose_ir = build_query_table(&response, true);
        assert_eq!(
            verbose_ir
                .columns
                .iter()
                .map(|c| c.label)
                .collect::<Vec<_>>(),
            vec![
                "SESSION",
                "STATUS",
                "MODE",
                "VENDOR",
                "UNREAD",
                "WORKSPACE",
                "DESCRIPTION",
                "CONVERSATION",
                "METADATA"
            ]
        );
        assert_eq!(
            verbose_ir.rows[0][7].text,
            "de56e7bd-6214-466f-809d-acc370b21fc8"
        );
        assert_eq!(verbose_ir.rows[0][8].text, "pane=surface-1, role=worker");
        assert_eq!(verbose_ir.rows[1][7].text, "-");
        assert_eq!(verbose_ir.rows[1][8].text, "-");

        // Verbose mode omits METADATA column when no row has metadata.
        let no_meta_response = QueryResponse::Sessions(vec![rows[1].clone()]);
        let verbose_no_meta = build_query_table(&no_meta_response, true);
        assert_eq!(
            verbose_no_meta
                .columns
                .iter()
                .map(|c| c.label)
                .collect::<Vec<_>>(),
            vec![
                "SESSION",
                "STATUS",
                "MODE",
                "VENDOR",
                "UNREAD",
                "WORKSPACE",
                "DESCRIPTION",
                "CONVERSATION"
            ]
        );
        assert_eq!(verbose_no_meta.rows[0][7].text, "-");

        // JSON mode serializes conversation_id and metadata when present and omits both when unset/empty.
        let envelope = CommandEnvelope::new(response);
        let json_out = format_query_json(&envelope).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert_eq!(
            parsed["items"][0]["conversation_id"],
            "de56e7bd-6214-466f-809d-acc370b21fc8"
        );
        assert_eq!(
            parsed["items"][0]["metadata"],
            serde_json::json!({ "pane": "surface-1", "role": "worker" })
        );
        assert!(parsed["items"][1].get("conversation_id").is_none());
        assert!(parsed["items"][1].get("metadata").is_none());
    }
}
