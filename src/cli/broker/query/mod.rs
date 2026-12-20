//! Uniform `agentelegraph query` and `agentelegraph unread` CLI subcommands over `POST /query`.
//!
//! Pure core functions handle flag-to-[`Query`] translation, duration/timestamp parsing, and
//! structured table IR projection across all four [`QueryView`] variants; [`run`] is a thin
//! async HTTP shell around [`BrokerClient::query`] / [`BrokerClient::query_with_auth`].

mod table;
#[cfg(test)]
mod tests;

use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

use agentelegraph::config::FlagOverrides;
use agentelegraph::core::{
    AckState, ClientVendor, CommandEnvelope, DeliveryState, DisplayFormat, MessageFilter,
    MessageId, Query, QueryResponse, QuerySort, QueryView, RecipientStatus, RegisterMode,
    SessionSelector, SummaryGroupBy, TimestampMs, append_awareness_footer, normalize_optional_text,
};

use super::credentials::resolve_credentials_from_env;
use super::{BrokerCliContext, open_broker_client, report_client_error};

use self::table::{build_query_table, render_query_table};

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
        .filter_map(|raw| normalize_optional_text(Some(raw)))
        .collect();

    let session_selector = SessionSelector {
        session_id: normalize_optional_text(args.session.as_deref()),
        conversation_id: normalize_optional_text(args.conversation_id.as_deref()),
        vendor: parsed_vendors,
        workspace: normalize_optional_text(args.workspace.as_deref()),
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
        from_session: normalize_optional_text(args.from.as_deref()),
        to_session: normalize_optional_text(args.to.as_deref()),
        peer: normalize_optional_text(args.peer.as_deref()),
        thread_id: normalize_optional_text(args.thread.as_deref()),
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

    let BrokerCliContext { effective, client } = match open_broker_client(config_path, flags) {
        Ok(ctx) => ctx,
        Err(code) => return code,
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
        Err(err) => return report_client_error(&err),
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
                format_query_envelope(payload, &effective.config.display, color, args.verbose)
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
