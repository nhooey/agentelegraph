//! Zero-LLM `agentelegraph messages` CLI subcommand over `POST /query`.
//!
//! Supports both conversation-history retrieval (`--peer`, `--since-id`, `--thread`, `--from`,
//! `--secret`) and uniform message query filters (`--to`, `--state`, `--status`, `--min-age`,
//! `--max-age`, `--created-after`, `--created-before`, `--sort`, `--no-body`) via the single
//! `POST /query` endpoint.

use std::path::Path;
use std::process::ExitCode;

use agentelegraph::config::FlagOverrides;
use agentelegraph::core::{
    AckState, BROKER_SYSTEM_SESSION_ID, CardRenderContext, DeliveryState, DisplayFormat,
    MessageCard, MessageFilter, MessageId, MessageQueryRow, Query, QueryResponse, QuerySort,
    QueryView, RecipientStatus, RenderTarget, TimestampMs, append_awareness_footer,
    build_broker_alert_card_parts, format_message_card, format_relative_age,
    is_broker_alert_metadata, normalize_optional_text, render_card,
};
use agentelegraph::util::now_unix_ms;

use super::credentials::{detect_cli_render_target, resolve_credentials_from_env};
use super::query::{self, QueryCliArgs};
use super::{BrokerCliContext, open_broker_client, report_client_error};

/// Parsed arguments for `agentelegraph messages`.
#[derive(Debug, Clone, Default)]
pub struct MessagesCliArgs {
    pub peer: Option<String>,
    pub thread: Option<String>,
    pub since_id: Option<i64>,
    pub limit: Option<usize>,
    pub from: Option<String>,
    pub session_id: Option<String>,
    pub secret: Option<String>,
    pub to: Option<String>,
    pub state: Vec<DeliveryState>,
    pub status: Vec<RecipientStatus>,
    pub sender_status: Vec<RecipientStatus>,
    pub ack_state: Vec<AckState>,
    pub ack_expired: Option<bool>,
    pub min_age: Option<String>,
    pub max_age: Option<String>,
    pub created_after: Option<String>,
    pub created_before: Option<String>,
    pub sort: Option<QuerySort>,
    pub no_body: bool,
    pub json: bool,
}

impl MessagesCliArgs {
    /// Returns `true` when any uniform-query-only message filter flag was provided.
    #[must_use]
    pub fn uses_uniform_query(&self) -> bool {
        self.to.is_some()
            || !self.state.is_empty()
            || !self.status.is_empty()
            || !self.sender_status.is_empty()
            || !self.ack_state.is_empty()
            || self.ack_expired.is_some()
            || self.min_age.is_some()
            || self.max_age.is_some()
            || self.created_after.is_some()
            || self.created_before.is_some()
            || self.sort.is_some()
            || self.no_body
    }

    /// Converts uniform-query flags on `agentelegraph messages` into [`QueryCliArgs`].
    ///
    /// Maps `--from` to the sender filter by default so metadata-only queries like
    /// `agentelegraph messages --from hank --to agnes --no-body` filter by sender without
    /// sending a secretless auth header. Only falls back to legacy caller-auth pairing
    /// (`session_id = --from`, `session_secret = --secret`) when `--session-id` is omitted,
    /// `--secret` is provided, `--no-body` is false, and `--from` contains no glob wildcards.
    #[must_use]
    pub fn to_query_args(&self) -> QueryCliArgs {
        let is_legacy_caller_from = self.session_id.is_none()
            && self.secret.is_some()
            && !self.no_body
            && self
                .from
                .as_deref()
                .is_some_and(|f| !f.contains('*') && !f.contains('?'));
        let (from_filter, session_id) = if is_legacy_caller_from {
            (None, self.from.clone())
        } else {
            (self.from.clone(), self.session_id.clone())
        };

        QueryCliArgs {
            view: QueryView::Messages,
            from: from_filter,
            to: self.to.clone(),
            peer: self.peer.clone(),
            thread: self.thread.clone(),
            since_id: self.since_id,
            state: self.state.clone(),
            status: self.status.clone(),
            sender_status: self.sender_status.clone(),
            ack_state: self.ack_state.clone(),
            ack_expired: self.ack_expired,
            min_age: self.min_age.clone(),
            max_age: self.max_age.clone(),
            created_after: self.created_after.clone(),
            created_before: self.created_before.clone(),
            sort: self.sort,
            limit: self.limit,
            no_body: self.no_body,
            session_id,
            session_secret: self.secret.clone(),
            json: self.json,
            ..QueryCliArgs::default()
        }
    }

    /// Builds a `POST /query` payload for conversation-history retrieval (`--peer`, `--thread`,
    /// `--since-id`, `--limit`).
    pub fn to_history_query(&self) -> Result<Query, String> {
        let since_id = self
            .since_id
            .map(|raw| MessageId::new(raw).map_err(|err| format!("invalid --since-id: {err}")))
            .transpose()?;
        let filter = MessageFilter {
            peer: normalize_optional_text(self.peer.as_deref()),
            thread_id: normalize_optional_text(self.thread.as_deref()),
            since_id,
            ..MessageFilter::default()
        };
        let messages = (filter != MessageFilter::default()).then_some(filter);
        let sort = if since_id.is_some() {
            Some(QuerySort::IdAsc)
        } else {
            Some(QuerySort::CreatedDesc)
        };
        let query = Query {
            view: QueryView::Messages,
            sessions: None,
            messages,
            group_by: None,
            sort,
            limit: self.limit,
            include_body: true,
        };
        query.validate().map_err(|err| err.to_string())?;
        Ok(query)
    }
}

/// Renders [`MessageQueryRow`] history rows as bidirectional message cards for human terminal output.
#[must_use]
pub fn format_message_rows(
    messages: &[MessageQueryRow],
    caller_session: Option<&str>,
    display: &DisplayFormat,
    target: RenderTarget,
    now: Option<TimestampMs>,
) -> String {
    if messages.is_empty() {
        return "No matching messages.".to_owned();
    }

    messages
        .iter()
        .map(|msg| {
            let ctx = CardRenderContext {
                fmt: display,
                target,
                terminal_width: None,
            };
            if msg.from_session.as_str() == BROKER_SYSTEM_SESSION_ID
                && is_broker_alert_metadata(&msg.metadata)
            {
                let card = build_broker_alert_card_parts(
                    msg.id.as_i64(),
                    msg.thread_id.as_deref(),
                    msg.body.as_deref().unwrap_or(""),
                    &msg.metadata,
                    display,
                );
                return render_card(&card, &ctx);
            }
            let is_outbound =
                caller_session.is_some_and(|caller| msg.from_session.as_str() == caller);
            let (prefix, peer_session) = if is_outbound {
                (&display.outbound_prefix, msg.to_session.as_str())
            } else {
                (&display.inbound_prefix, msg.from_session.as_str())
            };
            let sent_age = now.map(|ts| format_relative_age(ts, msg.created_at));
            let mut card = format_message_card(
                &MessageCard {
                    prefix,
                    peer_session,
                    thread_id: msg.thread_id.as_deref(),
                    id: msg.id.as_i64(),
                    sent_age: sent_age.as_deref(),
                    body: msg.body.as_deref().unwrap_or(""),
                },
                &ctx,
            );
            if let Some(lease_line) = format_message_lease_summary(msg) {
                card.push('\n');
                card.push_str(&lease_line);
            }
            card
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn format_message_lease_summary(msg: &MessageQueryRow) -> Option<String> {
    if !msg.require_ack && !msg.ack_expired {
        return None;
    }
    let mut parts = vec![
        format!("ack_state: {}", msg.ack_state),
        format!("delivery_attempts: {}", msg.delivery_attempts),
    ];
    if let Some(deadline) = msg.ack_deadline_at_ms {
        parts.push(format!("ack_deadline_at_ms: {}", deadline.as_i64()));
    }
    parts.push(format!("ack_expired: {}", msg.ack_expired));
    Some(parts.join(" | "))
}

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    args: &MessagesCliArgs,
) -> ExitCode {
    if args.uses_uniform_query() {
        let query_args = args.to_query_args();
        return query::run(config_path, flags, &query_args).await;
    }

    let query = match args.to_history_query() {
        Ok(query) => query,
        Err(err) => {
            eprintln!("messages error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let BrokerCliContext { effective, client } = match open_broker_client(config_path, flags) {
        Ok(ctx) => ctx,
        Err(code) => return code,
    };

    let caller_id = args.session_id.as_deref().or(args.from.as_deref());
    let creds = resolve_credentials_from_env(caller_id, args.secret.as_deref());

    let resp = match client
        .query_with_auth(
            &query,
            creds.session_id.as_deref(),
            creds.session_secret.as_deref(),
        )
        .await
    {
        Ok(resp) => resp,
        Err(err) => return report_client_error(&err),
    };

    let success = resp.is_success();
    match (args.json, resp.body) {
        (true, Ok(mut envelope)) => {
            if args.since_id.is_none()
                && let QueryResponse::Messages(ref mut messages) = envelope.data
            {
                messages.reverse();
            }
            match serde_json::to_string_pretty(&envelope.data) {
                Ok(rendered) => println!("{rendered}"),
                Err(err) => {
                    eprintln!("messages error: failed to format JSON: {err}");
                    return ExitCode::FAILURE;
                }
            }
        }
        (true, Err(api_err)) => match serde_json::to_string_pretty(&api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("messages error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(mut envelope)) => {
            let target = detect_cli_render_target();
            let now = TimestampMs::new(now_unix_ms()).ok();
            let messages = match &mut envelope.data {
                QueryResponse::Messages(messages) => {
                    if args.since_id.is_none() {
                        messages.reverse();
                    }
                    messages.as_slice()
                }
                QueryResponse::Sessions(_)
                | QueryResponse::Threads(_)
                | QueryResponse::Summary(_) => &[],
            };
            let base = format_message_rows(
                messages,
                creds.session_id.as_deref(),
                &effective.config.display,
                target,
                now,
            );
            let rendered = append_awareness_footer(
                &base,
                envelope.caller_awareness.as_ref(),
                &effective.config.display,
            );
            println!("{rendered}");
        }
        (false, Err(api_err)) => {
            eprintln!(
                "messages error (HTTP {}): {}",
                resp.status_code, api_err.error
            );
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
        AckState, BROKER_SYSTEM_SESSION_ID, DeliveryState, MessageId, MessageQueryRow, SessionId,
        UnreadTimeoutAlertMeta,
    };

    use super::*;

    #[test]
    fn format_message_rows_renders_empty_and_bidirectional_cards() {
        let display = agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let now = TimestampMs::new(1_700_000_010_000).unwrap();

        assert_eq!(
            format_message_rows(&[], Some("hank"), &display, RenderTarget::Plain, Some(now)),
            "No matching messages."
        );

        let history = vec![
            MessageQueryRow {
                id: MessageId::new(1).unwrap(),
                from_session: SessionId::parse("hank").unwrap(),
                to_session: SessionId::parse("agnes").unwrap(),
                thread_id: Some("Deploy".to_owned()),
                idempotency_key: None,
                body: Some("checking release".to_owned()),
                metadata: BTreeMap::new(),
                state: DeliveryState::Delivered,
                created_at: TimestampMs::new(1_700_000_001_000).unwrap(),
                delivered_at: Some(now),
                revoked_at: None,
                age_seconds: 9,
                sender_status: None,
                recipient_status: None,
                ack_state: AckState::Unacked,
                ack_updated_at_ms: None,
                ack_note: None,
                require_ack: true,
                ack_timeout_seconds: Some(30),
                ack_deadline_at_ms: Some(TimestampMs::new(1_700_000_009_000).unwrap()),
                delivery_attempts: 1,
                ack_expired: true,
                unread_alert_at: None,
                unread_alert_sent_at: None,
                ack_expiry_alert_sent_at: None,
            },
            MessageQueryRow {
                id: MessageId::new(2).unwrap(),
                from_session: SessionId::parse("agnes").unwrap(),
                to_session: SessionId::parse("hank").unwrap(),
                thread_id: Some("Deploy".to_owned()),
                idempotency_key: None,
                body: Some("looks green".to_owned()),
                metadata: BTreeMap::new(),
                state: DeliveryState::Delivered,
                created_at: TimestampMs::new(1_700_000_005_000).unwrap(),
                delivered_at: Some(now),
                revoked_at: None,
                age_seconds: 5,
                sender_status: None,
                recipient_status: None,
                ack_state: AckState::Unacked,
                ack_updated_at_ms: None,
                ack_note: None,
                require_ack: false,
                ack_timeout_seconds: None,
                ack_deadline_at_ms: None,
                delivery_attempts: 1,
                ack_expired: false,
                unread_alert_at: None,
                unread_alert_sent_at: None,
                ack_expiry_alert_sent_at: None,
            },
        ];
        let rendered = format_message_rows(
            &history,
            Some("hank"),
            &display,
            RenderTarget::Plain,
            Some(now),
        );
        assert!(rendered.contains(&display.outbound_prefix));
        assert!(rendered.contains(&display.inbound_prefix));
        assert!(rendered.contains("agnes"));
        assert!(rendered.contains("checking release"));
        assert!(rendered.contains("looks green"));
        assert!(rendered.contains("ack_expired: true"));
        assert!(rendered.contains("delivery_attempts: 1"));
        assert!(rendered.contains("ack_deadline_at_ms: 1700000009000"));
    }

    #[test]
    fn format_message_rows_renders_unread_timeout_alerts_with_alert_card() {
        let display = agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let now = TimestampMs::new(1_700_000_010_000).unwrap();

        let alert_row = MessageQueryRow {
            id: MessageId::new(99).unwrap(),
            from_session: SessionId::parse(BROKER_SYSTEM_SESSION_ID).unwrap(),
            to_session: SessionId::parse("hank").unwrap(),
            thread_id: Some("Release".to_owned()),
            idempotency_key: None,
            body: Some(
                "Unread after 5m: message #42 to \"reviewer\" is still pending (recipient status: idle)."
                    .to_owned(),
            ),
            metadata: UnreadTimeoutAlertMeta {
                original_message_id: MessageId::new(42).unwrap(),
                original_to_session: SessionId::parse("reviewer").unwrap(),
                recipient_status: RecipientStatus::Idle,
                waited_seconds: 300,
            }
            .to_metadata(),
            state: DeliveryState::Delivered,
            created_at: TimestampMs::new(1_700_000_005_000).unwrap(),
            delivered_at: Some(now),
            revoked_at: None,
            age_seconds: 5,
            sender_status: None,
            recipient_status: None,
            ack_state: AckState::Unacked,
            ack_updated_at_ms: None,
            ack_note: None,
            require_ack: false,
            ack_timeout_seconds: None,
            ack_deadline_at_ms: None,
            delivery_attempts: 1,
            ack_expired: false,
            unread_alert_at: None,
            unread_alert_sent_at: None,
            ack_expiry_alert_sent_at: None,
        };

        assert_eq!(
            format_message_rows(
                std::slice::from_ref(&alert_row),
                Some("hank"),
                &display,
                RenderTarget::Plain,
                Some(now),
            ),
            "⏳ ❯ Unread after 5m: 🤖·reviewer  🧵·\"Release\"  🔖·42 (still pending, idle)"
        );

        let mut ack_alert_row = alert_row;
        ack_alert_row.body = Some(
            "Ack lease expired after 2m: message #42 to \"reviewer\" is still started (recipient status: stale)."
                .to_owned(),
        );
        ack_alert_row.metadata = agentelegraph::core::AckTimeoutAlertMeta {
            original_message_id: MessageId::new(42).unwrap(),
            original_to_session: SessionId::parse("reviewer").unwrap(),
            ack_state: AckState::Started,
            recipient_status: RecipientStatus::Stale,
            waited_seconds: 120,
        }
        .to_metadata();
        assert_eq!(
            format_message_rows(
                &[ack_alert_row],
                Some("hank"),
                &display,
                RenderTarget::Plain,
                Some(now),
            ),
            "⏳ ❯ Ack lease expired after 2m: 🤖·reviewer  🧵·\"Release\"  🔖·42 (still started, stale)"
        );
    }

    #[test]
    fn to_query_args_distinguishes_sender_filter_from_legacy_caller_auth() {
        // Metadata-only sender filter: `--from` maps to sender filter, never partial auth.
        let metadata_filter = MessagesCliArgs {
            from: Some("hank".to_owned()),
            to: Some("agnes".to_owned()),
            no_body: true,
            ..MessagesCliArgs::default()
        }
        .to_query_args();
        assert_eq!(metadata_filter.view, QueryView::Messages);
        assert_eq!(metadata_filter.from.as_deref(), Some("hank"));
        assert_eq!(metadata_filter.to.as_deref(), Some("agnes"));
        assert!(metadata_filter.no_body);
        assert_eq!(metadata_filter.session_id, None);
        assert_eq!(metadata_filter.session_secret, None);

        // Legacy caller auth pairing: `--from hank --secret sec --state pending`.
        let legacy_auth = MessagesCliArgs {
            from: Some("hank".to_owned()),
            secret: Some("sec".to_owned()),
            state: vec![DeliveryState::Pending],
            ..MessagesCliArgs::default()
        }
        .to_query_args();
        assert_eq!(legacy_auth.from, None);
        assert_eq!(legacy_auth.session_id.as_deref(), Some("hank"));
        assert_eq!(legacy_auth.session_secret.as_deref(), Some("sec"));
        assert_eq!(legacy_auth.state, vec![DeliveryState::Pending]);

        // Explicit `--session-id` keeps `--from` as sender filter even with `--secret`.
        let explicit_auth = MessagesCliArgs {
            from: Some("hank".to_owned()),
            session_id: Some("agnes".to_owned()),
            secret: Some("sec".to_owned()),
            state: vec![DeliveryState::Pending],
            ..MessagesCliArgs::default()
        }
        .to_query_args();
        assert_eq!(explicit_auth.from.as_deref(), Some("hank"));
        assert_eq!(explicit_auth.session_id.as_deref(), Some("agnes"));
        assert_eq!(explicit_auth.session_secret.as_deref(), Some("sec"));

        // Glob `--from` with `--secret` stays a sender filter rather than caller session ID.
        let glob_from = MessagesCliArgs {
            from: Some("hank-*".to_owned()),
            secret: Some("sec".to_owned()),
            state: vec![DeliveryState::Pending],
            ..MessagesCliArgs::default()
        }
        .to_query_args();
        assert_eq!(glob_from.from.as_deref(), Some("hank-*"));
        assert_eq!(glob_from.session_id, None);
        assert_eq!(glob_from.session_secret.as_deref(), Some("sec"));
    }
}
