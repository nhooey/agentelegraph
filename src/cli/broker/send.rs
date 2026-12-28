//! Zero-LLM `agentelegraph send` CLI fast-path over `POST /messages/send`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use agentelegraph::config::FlagOverrides;
use agentelegraph::core::{
    CardRenderContext, ClientVendor, DisplayFormat, MessageCard, MultiMessageCard,
    MultiRecipientItem, RecipientStatus, RegisterMode, RenderTarget, SessionFilter, TimestampMs,
    format_message_card, format_multi_message_card, format_outbound_confirmation_with_state,
    format_relative_age,
};
use agentelegraph::protocol::http::{SendMessageParams, SendMessageResponse};
use agentelegraph::util::now_unix_ms;

use super::credentials::{detect_cli_render_target, resolve_credentials_from_env};
use super::{BrokerCliContext, emit_broker_envelope, open_broker_client, report_client_error};

/// Parsed CLI options for `agentelegraph send`.
#[derive(Debug, Clone, Default)]
pub struct SendCliArgs {
    pub to_session: Option<String>,
    pub body_positional: Option<String>,
    pub body_flag: Option<String>,
    pub stdin: bool,
    pub to_filter_json: Option<String>,
    pub filter_session_id: Option<String>,
    pub filter_conversation_id: Option<String>,
    pub filter_vendor: Vec<String>,
    pub filter_workspace: Option<String>,
    pub filter_mode: Vec<RegisterMode>,
    pub filter_status: Vec<RecipientStatus>,
    pub exclude_sessions: Vec<String>,
    pub include_self: bool,
    pub max_recipients: Option<usize>,
    pub min_recipients: Option<usize>,
    pub thread: Option<String>,
    pub idempotency_key: Option<String>,
    pub require_ack: bool,
    pub ack_timeout_seconds: Option<u64>,
    pub notify_if_unread_after_seconds: Option<u64>,
    pub wait_reply: Option<u64>,
    pub from: Option<String>,
    pub secret: Option<String>,
    pub dry_run: bool,
    pub json: bool,
}

/// Builds a [`SendMessageParams`] payload from CLI arguments, body source, and resolved credentials.
pub fn build_send_params(
    args: &SendCliArgs,
    stdin_body: Option<String>,
    from_session: Option<String>,
    session_secret: Option<String>,
) -> Result<SendMessageParams, String> {
    let has_filter_facets = args.to_filter_json.is_some()
        || args.filter_session_id.is_some()
        || args.filter_conversation_id.is_some()
        || !args.filter_vendor.is_empty()
        || args.filter_workspace.is_some()
        || !args.filter_mode.is_empty()
        || !args.filter_status.is_empty()
        || !args.exclude_sessions.is_empty()
        || args.include_self;

    let has_explicit_body = args.stdin || args.body_flag.is_some();
    let (to_session, positional_body) = if has_filter_facets {
        if args.to_session.is_some() && (args.body_positional.is_some() || has_explicit_body) {
            return Err(
                "cannot combine positional <to_session> with --to-filter / --filter-* flags"
                    .to_owned(),
            );
        }
        // When filtering without `--body` or `--stdin`, a single positional argument is interpreted as the message body.
        (
            None,
            args.body_positional
                .clone()
                .or_else(|| args.to_session.clone()),
        )
    } else {
        (args.to_session.clone(), args.body_positional.clone())
    };

    let to_filter = if let Some(raw_json) = args.to_filter_json.as_deref() {
        let mut parsed: SessionFilter = serde_json::from_str(raw_json)
            .map_err(|err| format!("invalid --to-filter JSON: {err}"))?;
        apply_filter_facet_overrides(&mut parsed, args)?;
        Some(parsed)
    } else if has_filter_facets {
        let mut filter = SessionFilter::default();
        apply_filter_facet_overrides(&mut filter, args)?;
        Some(filter)
    } else {
        None
    };

    let body = if args.stdin {
        stdin_body.unwrap_or_default()
    } else if let Some(explicit) = args.body_flag.clone() {
        explicit
    } else if let Some(pos) = positional_body {
        pos
    } else {
        return Err("missing message body: pass <body>, --body <text>, or --stdin".to_owned());
    };

    Ok(SendMessageParams {
        from_session,
        to_session,
        to_filter,
        max_recipients: args.max_recipients,
        min_recipients: args.min_recipients,
        dry_run: args.dry_run,
        body,
        thread_id: args.thread.clone(),
        idempotency_key: args.idempotency_key.clone(),
        metadata: BTreeMap::new(),
        session_secret,
        wait_reply_seconds: args.wait_reply,
        require_ack: args.require_ack.then_some(true),
        ack_timeout_seconds: args.ack_timeout_seconds,
        notify_if_unread_after_seconds: args.notify_if_unread_after_seconds,
    })
}

fn apply_filter_facet_overrides(
    filter: &mut SessionFilter,
    args: &SendCliArgs,
) -> Result<(), String> {
    if let Some(ref sid) = args.filter_session_id {
        filter.session_id = Some(sid.clone());
    }
    if let Some(ref cid) = args.filter_conversation_id {
        filter.conversation_id = Some(cid.clone());
    }
    for raw_vendor in &args.filter_vendor {
        let parsed = ClientVendor::parse(raw_vendor)
            .map_err(|err| format!("invalid --filter-vendor \"{raw_vendor}\": {err}"))?;
        filter.vendor.push(parsed);
    }
    if let Some(ref ws) = args.filter_workspace {
        filter.workspace = Some(ws.clone());
    }
    filter.mode.extend(args.filter_mode.iter().copied());
    filter.status.extend(args.filter_status.iter().copied());
    filter
        .exclude_sessions
        .extend(args.exclude_sessions.iter().cloned());
    if args.include_self {
        filter.exclude_self = Some(false);
    }
    Ok(())
}

/// Renders a [`SendMessageResponse`] for human terminal output using `display` and `target`.
pub fn format_send_response(
    resp: &SendMessageResponse,
    body: &str,
    thread_id: Option<&str>,
    display: &DisplayFormat,
    target: RenderTarget,
    now: Option<TimestampMs>,
) -> String {
    let mut sections: Vec<String> = Vec::new();

    if let Some(ref msg) = resp.message {
        if let Some(ref reply) = resp.reply
            && reply.body.is_none()
            && let Some(rendered) = resp.rendered.as_deref()
        {
            return rendered.to_owned();
        }
        let mut confirmation = format_outbound_confirmation_with_state(
            &display.outbound_prefix,
            msg.to_session.as_str(),
            msg.thread_id.as_deref(),
            msg.id.as_i64(),
            msg.status.state(),
            display,
            target,
        );
        if resp.deduplicated {
            if msg.status.is_queued_for_peer() && confirmation.ends_with(" (queued_for_peer)") {
                confirmation.truncate(confirmation.len() - " (queued_for_peer)".len());
                confirmation.push_str(" (queued_for_peer, deduplicated)");
            } else {
                confirmation.push_str(" (deduplicated)");
            }
        }
        sections.push(confirmation);
        if !msg.status.is_queued_for_peer()
            && let Some(ref warning) = resp.recipient_warning
        {
            sections.push(warning.clone());
        }
        if let Some(ref reply) = resp.reply {
            let sent_age = reply
                .status
                .delivered_at()
                .or(now)
                .map(|ts| format_relative_age(ts, reply.created_at));
            let reply_card = format_message_card(
                &MessageCard {
                    prefix: &display.inbound_prefix,
                    peer_session: reply.from_session.as_str(),
                    thread_id: reply.thread_id.as_deref(),
                    id: reply.id.as_i64(),
                    sent_age: sent_age.as_deref(),
                    body: reply.body.as_deref().unwrap_or(""),
                },
                &CardRenderContext {
                    fmt: display,
                    target,
                    terminal_width: None,
                },
            );
            sections.push(reply_card);
        } else if resp.reply_timed_out {
            sections.push("Timed out waiting for a reply.".to_owned());
        }
    } else if resp.dry_run {
        let matched = resp.matched_sessions.as_deref().unwrap_or(&[]);
        let items: Vec<MultiRecipientItem<'_>> = matched
            .iter()
            .map(|id| MultiRecipientItem {
                session_id: id.as_str(),
                message_id: None,
            })
            .collect();
        sections.push(format_multi_message_card(
            &MultiMessageCard {
                prefix: &display.outbound_prefix,
                recipients: &items,
                thread_id,
                body,
                dry_run: true,
            },
            &CardRenderContext {
                fmt: display,
                target,
                terminal_width: None,
            },
        ));
    } else if let Some(ref deliveries) = resp.deliveries {
        let items: Vec<MultiRecipientItem<'_>> = deliveries
            .iter()
            .map(|d| MultiRecipientItem {
                session_id: d.message.to_session.as_str(),
                message_id: Some(d.message.id.as_i64()),
            })
            .collect();
        let thread = deliveries
            .first()
            .and_then(|d| d.message.thread_id.as_deref())
            .or(thread_id);
        sections.push(format_multi_message_card(
            &MultiMessageCard {
                prefix: &display.outbound_prefix,
                recipients: &items,
                thread_id: thread,
                body,
                dry_run: false,
            },
            &CardRenderContext {
                fmt: display,
                target,
                terminal_width: None,
            },
        ));
        for delivery in deliveries {
            if let Some(ref warning) = delivery.recipient_warning {
                sections.push(warning.clone());
            }
        }
    } else if let Some(rendered) = resp.rendered.as_deref() {
        sections.push(rendered.to_owned());
    }

    sections.join("\n")
}

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    args: &SendCliArgs,
) -> ExitCode {
    let BrokerCliContext { effective, client } = match open_broker_client(config_path, flags) {
        Ok(ctx) => ctx,
        Err(code) => return code,
    };

    let stdin_body = if args.stdin {
        let mut buf = String::new();
        if let Err(err) =
            tokio::io::AsyncReadExt::read_to_string(&mut tokio::io::stdin(), &mut buf).await
        {
            eprintln!("send error: failed to read stdin: {err}");
            return ExitCode::FAILURE;
        }
        Some(buf)
    } else {
        None
    };

    let creds = resolve_credentials_from_env(args.from.as_deref(), args.secret.as_deref());
    let params = match build_send_params(args, stdin_body, creds.session_id, creds.session_secret) {
        Ok(params) => params,
        Err(err) => {
            eprintln!("send error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let resp = match client.send_message(&params).await {
        Ok(resp) => resp,
        Err(err) => return report_client_error(&err),
    };

    emit_broker_envelope(
        &resp,
        "send",
        args.json,
        &effective.config.display,
        None,
        |payload| {
            let target = detect_cli_render_target();
            let now = TimestampMs::new(now_unix_ms()).ok();
            format_send_response(
                payload,
                &params.body,
                params.thread_id.as_deref(),
                &effective.config.display,
                target,
                now,
            )
        },
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use agentelegraph::core::{DeliveryStatus, MessageId, SessionId};
    use agentelegraph::protocol::mcp::{SentMessageSummary, WaitMessageItem};

    use super::*;

    #[test]
    fn build_send_params_handles_positional_stdin_and_filter_facets() {
        // Direct positional send
        let direct = SendCliArgs {
            to_session: Some("peer-1".to_owned()),
            body_positional: Some("hello peer".to_owned()),
            thread: Some("Greeting".to_owned()),
            idempotency_key: Some("req-001".to_owned()),
            require_ack: true,
            ack_timeout_seconds: Some(45),
            notify_if_unread_after_seconds: Some(120),
            wait_reply: Some(10),
            ..SendCliArgs::default()
        };
        let params =
            build_send_params(&direct, None, Some("me".to_owned()), Some("sec".to_owned()))
                .unwrap();
        assert_eq!(params.to_session.as_deref(), Some("peer-1"));
        assert_eq!(params.body, "hello peer");
        assert_eq!(params.thread_id.as_deref(), Some("Greeting"));
        assert_eq!(params.idempotency_key.as_deref(), Some("req-001"));
        assert_eq!(params.require_ack, Some(true));
        assert_eq!(params.ack_timeout_seconds, Some(45));
        assert_eq!(params.notify_if_unread_after_seconds, Some(120));
        assert_eq!(params.wait_reply_seconds, Some(10));
        assert_eq!(params.from_session.as_deref(), Some("me"));
        assert_eq!(params.session_secret.as_deref(), Some("sec"));

        // Stdin body
        let stdin_args = SendCliArgs {
            to_session: Some("peer-1".to_owned()),
            stdin: true,
            ..SendCliArgs::default()
        };
        let params =
            build_send_params(&stdin_args, Some("from stdin".to_owned()), None, None).unwrap();
        assert_eq!(params.body, "from stdin");

        // Filtered send with single positional treated as body
        let filtered = SendCliArgs {
            to_session: Some("broadcast body".to_owned()),
            filter_conversation_id: Some("conv-*".to_owned()),
            filter_vendor: vec!["codex".to_owned()],
            filter_mode: vec![RegisterMode::Listen],
            filter_status: vec![RecipientStatus::Listening],
            max_recipients: Some(3),
            min_recipients: Some(1),
            dry_run: true,
            ..SendCliArgs::default()
        };
        let params = build_send_params(&filtered, None, None, None).unwrap();
        assert!(params.to_session.is_none());
        assert_eq!(params.body, "broadcast body");
        assert_eq!(params.max_recipients, Some(3));
        assert_eq!(params.min_recipients, Some(1));
        assert!(params.dry_run);
        let filter = params.to_filter.unwrap();
        assert_eq!(filter.conversation_id.as_deref(), Some("conv-*"));
        assert_eq!(filter.vendor.len(), 1);
        assert_eq!(filter.mode, vec![RegisterMode::Listen]);
        assert_eq!(filter.status, vec![RecipientStatus::Listening]);
    }

    #[test]
    fn format_send_response_renders_confirmation_and_correlated_reply() {
        let display = agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let now = TimestampMs::new(1_700_000_005_000).unwrap();
        let sent = SentMessageSummary {
            id: MessageId::new(10).unwrap(),
            from_session: SessionId::parse("me").unwrap(),
            to_session: SessionId::parse("peer").unwrap(),
            thread_id: Some("Ping".to_owned()),
            idempotency_key: None,
            metadata: BTreeMap::new(),
            status: DeliveryStatus::Pending,
            created_at: TimestampMs::new(1_700_000_000_000).unwrap(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
        };
        let reply = WaitMessageItem {
            id: MessageId::new(11).unwrap(),
            from_session: SessionId::parse("peer").unwrap(),
            to_session: SessionId::parse("me").unwrap(),
            thread_id: Some("Ping".to_owned()),
            body: Some("pong!".to_owned()),
            metadata: BTreeMap::new(),
            status: DeliveryStatus::Delivered { at: now },
            created_at: TimestampMs::new(1_700_000_002_000).unwrap(),
            require_ack: false,
            ack_deadline_at_ms: None,
            delivery_attempts: 1,
        };
        let resp = SendMessageResponse {
            message: Some(sent),
            pushed_via_claude_channel: Some(false),
            recipient_status: Some(RecipientStatus::Listening),
            recipient_last_seen_at: Some(now),
            recipient_warning: None,
            deliveries: None,
            matched_sessions: None,
            recipients_count: None,
            dry_run: false,
            deduplicated: false,
            reply: Some(reply),
            reply_timed_out: false,
            echo_rendered: false,
            rendered: None,
        };
        let rendered = format_send_response(
            &resp,
            "ping",
            Some("Ping"),
            &display,
            RenderTarget::Plain,
            Some(now),
        );
        assert!(rendered.contains("peer"));
        assert!(rendered.contains("pong!"));
    }

    #[test]
    fn build_send_params_rejects_to_session_combined_with_filters_across_all_body_modes() {
        let positional = SendCliArgs {
            to_session: Some("peer-1".to_owned()),
            body_positional: Some("hello".to_owned()),
            filter_vendor: vec!["codex".to_owned()],
            ..SendCliArgs::default()
        };
        assert!(
            build_send_params(&positional, None, None, None)
                .unwrap_err()
                .contains("cannot combine positional <to_session>")
        );

        let body_flag = SendCliArgs {
            to_session: Some("peer-1".to_owned()),
            body_flag: Some("hello".to_owned()),
            filter_vendor: vec!["codex".to_owned()],
            ..SendCliArgs::default()
        };
        assert!(
            build_send_params(&body_flag, None, None, None)
                .unwrap_err()
                .contains("cannot combine positional <to_session>")
        );

        let stdin_mode = SendCliArgs {
            to_session: Some("peer-1".to_owned()),
            stdin: true,
            filter_vendor: vec!["codex".to_owned()],
            ..SendCliArgs::default()
        };
        assert!(
            build_send_params(&stdin_mode, Some("hello".to_owned()), None, None)
                .unwrap_err()
                .contains("cannot combine positional <to_session>")
        );

        let valid_body_flag = SendCliArgs {
            body_flag: Some("broadcast via flag".to_owned()),
            filter_vendor: vec!["codex".to_owned()],
            ..SendCliArgs::default()
        };
        let params = build_send_params(&valid_body_flag, None, None, None).unwrap();
        assert!(params.to_session.is_none());
        assert_eq!(params.body, "broadcast via flag");

        let valid_stdin = SendCliArgs {
            stdin: true,
            filter_vendor: vec!["codex".to_owned()],
            ..SendCliArgs::default()
        };
        let params = build_send_params(
            &valid_stdin,
            Some("broadcast via stdin".to_owned()),
            None,
            None,
        )
        .unwrap();
        assert!(params.to_session.is_none());
        assert_eq!(params.body, "broadcast via stdin");
    }

    #[test]
    fn format_send_response_renders_dry_run_ahead_of_deliveries_and_preserves_thread() {
        let display = agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let resp = SendMessageResponse {
            message: None,
            pushed_via_claude_channel: None,
            recipient_status: None,
            recipient_last_seen_at: None,
            recipient_warning: None,
            deliveries: Some(Vec::new()),
            matched_sessions: Some(vec![
                SessionId::parse("peer-a").unwrap(),
                SessionId::parse("peer-b").unwrap(),
            ]),
            recipients_count: Some(2),
            dry_run: true,
            deduplicated: false,
            reply: None,
            reply_timed_out: false,
            echo_rendered: false,
            rendered: None,
        };
        let rendered = format_send_response(
            &resp,
            "preview text",
            Some("DryThread"),
            &display,
            RenderTarget::Plain,
            None,
        );
        assert!(rendered.contains("[dry-run]"), "got: {rendered}");
        assert!(rendered.contains("DryThread"), "got: {rendered}");
        assert!(rendered.contains("Matched:"), "got: {rendered}");
        assert!(rendered.contains("peer-a"), "got: {rendered}");
        assert!(rendered.contains("peer-b"), "got: {rendered}");
        assert!(rendered.contains("preview text"), "got: {rendered}");
    }

    #[test]
    fn format_send_response_falls_back_to_rendered_for_metadata_only_reply() {
        let display = agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let now = TimestampMs::new(1_700_000_005_000).unwrap();
        let sent = SentMessageSummary {
            id: MessageId::new(10).unwrap(),
            from_session: SessionId::parse("codex-me").unwrap(),
            to_session: SessionId::parse("peer").unwrap(),
            thread_id: Some("Ping".to_owned()),
            idempotency_key: None,
            metadata: BTreeMap::new(),
            status: DeliveryStatus::Pending,
            created_at: TimestampMs::new(1_700_000_000_000).unwrap(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
        };
        let metadata_only_reply = WaitMessageItem {
            id: MessageId::new(11).unwrap(),
            from_session: SessionId::parse("peer").unwrap(),
            to_session: SessionId::parse("codex-me").unwrap(),
            thread_id: Some("Ping".to_owned()),
            body: None,
            metadata: BTreeMap::new(),
            status: DeliveryStatus::Delivered { at: now },
            created_at: TimestampMs::new(1_700_000_002_000).unwrap(),
            require_ack: false,
            ack_deadline_at_ms: None,
            delivery_attempts: 1,
        };
        let expected_rendered = "📤 ❯❯❯ 🤖·`peer`  🧵·\"Ping\"  🔖·`10`\n\n📩 ❮❮❮ 🤖·`peer`  🧵·\"Ping\"  🔖·`11`\n> pong from metadata_only";
        let resp = SendMessageResponse {
            message: Some(sent),
            pushed_via_claude_channel: Some(false),
            recipient_status: Some(RecipientStatus::Listening),
            recipient_last_seen_at: Some(now),
            recipient_warning: None,
            deliveries: None,
            matched_sessions: None,
            recipients_count: None,
            dry_run: false,
            deduplicated: false,
            reply: Some(metadata_only_reply),
            reply_timed_out: false,
            echo_rendered: true,
            rendered: Some(expected_rendered.to_owned()),
        };
        let rendered = format_send_response(
            &resp,
            "ping",
            Some("Ping"),
            &display,
            RenderTarget::Plain,
            Some(now),
        );
        assert_eq!(rendered, expected_rendered);
    }

    #[test]
    fn format_send_response_renders_queued_for_peer_without_stale_warnings() {
        let display = agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let now = TimestampMs::new(1_700_000_005_000).unwrap();
        let sent = SentMessageSummary {
            id: MessageId::new(42).unwrap(),
            from_session: SessionId::parse("hank").unwrap(),
            to_session: SessionId::parse("agnes@laptop-2").unwrap(),
            thread_id: Some("Sync".to_owned()),
            idempotency_key: None,
            metadata: BTreeMap::new(),
            status: DeliveryStatus::QueuedForPeer,
            created_at: TimestampMs::new(1_700_000_000_000).unwrap(),
            require_ack: false,
            ack_timeout_seconds: None,
            unread_alert_at: None,
        };
        let resp = SendMessageResponse {
            message: Some(sent),
            pushed_via_claude_channel: None,
            recipient_status: None,
            recipient_last_seen_at: None,
            recipient_warning: Some("⚠️ peer is stale".to_owned()),
            deliveries: None,
            matched_sessions: None,
            recipients_count: None,
            dry_run: false,
            deduplicated: false,
            reply: None,
            reply_timed_out: false,
            echo_rendered: false,
            rendered: None,
        };
        let rendered = format_send_response(
            &resp,
            "hello",
            Some("Sync"),
            &display,
            RenderTarget::Plain,
            Some(now),
        );
        assert!(rendered.contains("(queued_for_peer)"));
        assert!(!rendered.contains("stale"));

        let dedup_resp = SendMessageResponse {
            deduplicated: true,
            ..resp
        };
        let dedup_rendered = format_send_response(
            &dedup_resp,
            "hello",
            Some("Sync"),
            &display,
            RenderTarget::Plain,
            Some(now),
        );
        assert!(dedup_rendered.contains("(queued_for_peer, deduplicated)"));
    }
}
