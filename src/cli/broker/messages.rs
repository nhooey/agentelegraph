//! Zero-LLM `agentelegraph messages` CLI fast-path over `GET /messages`.

use std::path::Path;
use std::process::ExitCode;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::{
    CardRenderContext, DisplayFormat, MessageCard, RenderTarget, TimestampMs, format_message_card,
    format_relative_age,
};
use agentelegraph::protocol::http::{ListMessagesQueryParams, MessageHistoryResponse};
use agentelegraph::util::now_unix_ms;

use super::credentials::{detect_cli_render_target, resolve_credentials_from_env};

/// Parsed arguments for `agentelegraph messages`.
#[derive(Debug, Clone, Default)]
pub struct MessagesCliArgs {
    pub peer: Option<String>,
    pub thread: Option<String>,
    pub since_id: Option<i64>,
    pub limit: Option<usize>,
    pub from: Option<String>,
    pub secret: Option<String>,
    pub json: bool,
}

/// Renders a [`MessageHistoryResponse`] for human terminal output using `display` and `target`.
#[must_use]
pub fn format_messages_response(
    resp: &MessageHistoryResponse,
    caller_session: Option<&str>,
    display: &DisplayFormat,
    target: RenderTarget,
    now: Option<TimestampMs>,
) -> String {
    if resp.messages.is_empty() {
        return "No matching messages.".to_owned();
    }

    resp.messages
        .iter()
        .map(|msg| {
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
                    body: &msg.body,
                },
                &CardRenderContext {
                    fmt: display,
                    target,
                    terminal_width: None,
                },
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

fn format_message_lease_summary(msg: &agentelegraph::core::MessageRecord) -> Option<String> {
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

    let creds = resolve_credentials_from_env(args.from.as_deref(), args.secret.as_deref());
    let query = ListMessagesQueryParams {
        peer: args.peer.clone(),
        thread_id: args.thread.clone(),
        since_id: args.since_id,
        limit: args.limit,
    };

    let client = match BrokerClient::from_socket_addr(bind_addr, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let resp = match client
        .list_messages(
            creds.session_id.as_deref(),
            creds.session_secret.as_deref(),
            &query,
        )
        .await
    {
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
        (true, Ok(payload)) => match serde_json::to_string_pretty(payload) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("messages error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("messages error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            let target = detect_cli_render_target();
            let now = TimestampMs::new(now_unix_ms()).ok();
            println!(
                "{}",
                format_messages_response(
                    payload,
                    creds.session_id.as_deref(),
                    &effective.config.display,
                    target,
                    now,
                )
            );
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

    use agentelegraph::core::{AckState, DeliveryStatus, MessageId, MessageRecord, SessionId};

    use super::*;

    #[test]
    fn format_messages_response_renders_empty_and_bidirectional_cards() {
        let display = agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let now = TimestampMs::new(1_700_000_010_000).unwrap();

        let empty = MessageHistoryResponse {
            messages: Vec::new(),
        };
        assert_eq!(
            format_messages_response(
                &empty,
                Some("hank"),
                &display,
                RenderTarget::Plain,
                Some(now),
            ),
            "No matching messages."
        );

        let history = MessageHistoryResponse {
            messages: vec![
                MessageRecord {
                    id: MessageId::new(1).unwrap(),
                    from_session: SessionId::parse("hank").unwrap(),
                    to_session: SessionId::parse("agnes").unwrap(),
                    thread_id: Some("Deploy".to_owned()),
                    idempotency_key: None,
                    body: "checking release".to_owned(),
                    metadata: BTreeMap::new(),
                    status: DeliveryStatus::Delivered { at: now },
                    created_at: TimestampMs::new(1_700_000_001_000).unwrap(),
                    ack_state: AckState::Unacked,
                    ack_updated_at_ms: None,
                    ack_note: None,
                    require_ack: true,
                    ack_timeout_seconds: Some(30),
                    ack_deadline_at_ms: Some(TimestampMs::new(1_700_000_009_000).unwrap()),
                    delivery_attempts: 1,
                    ack_expired: true,
                },
                MessageRecord {
                    id: MessageId::new(2).unwrap(),
                    from_session: SessionId::parse("agnes").unwrap(),
                    to_session: SessionId::parse("hank").unwrap(),
                    thread_id: Some("Deploy".to_owned()),
                    idempotency_key: None,
                    body: "looks green".to_owned(),
                    metadata: BTreeMap::new(),
                    status: DeliveryStatus::Delivered { at: now },
                    created_at: TimestampMs::new(1_700_000_005_000).unwrap(),
                    ack_state: AckState::Unacked,
                    ack_updated_at_ms: None,
                    ack_note: None,
                    require_ack: false,
                    ack_timeout_seconds: None,
                    ack_deadline_at_ms: None,
                    delivery_attempts: 1,
                    ack_expired: false,
                },
            ],
        };
        let rendered = format_messages_response(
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
}
