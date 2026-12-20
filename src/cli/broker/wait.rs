//! Zero-LLM `agentelegraph wait` CLI fast-path over `POST /messages/wait`.

use std::path::Path;
use std::process::ExitCode;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::{
    CardRenderContext, DisplayFormat, MessageCard, RenderTarget, TimestampMs,
    build_unread_alert_card_parts, format_message_card, format_relative_age,
    is_unread_timeout_alert_metadata, render_card,
};
use agentelegraph::protocol::http::{WaitForMessageParams, WaitForMessageResponse};
use agentelegraph::util::now_unix_ms;

use super::credentials::{detect_cli_render_target, resolve_credentials_from_env};

/// Renders a [`WaitForMessageResponse`] for human terminal output using `display` and `target`.
pub fn format_wait_response(
    resp: &WaitForMessageResponse,
    timeout_seconds: i64,
    display: &DisplayFormat,
    target: RenderTarget,
    now: Option<TimestampMs>,
) -> String {
    if !resp.messages.is_empty() {
        let all_have_bodies = resp.messages.iter().all(|m| m.body.is_some());
        if all_have_bodies {
            return resp
                .messages
                .iter()
                .map(|msg| {
                    let ctx = CardRenderContext {
                        fmt: display,
                        target,
                        terminal_width: None,
                    };
                    if is_unread_timeout_alert_metadata(&msg.metadata) {
                        let card = build_unread_alert_card_parts(
                            msg.id.as_i64(),
                            msg.thread_id.as_deref(),
                            msg.body.as_deref().unwrap_or(""),
                            &msg.metadata,
                            display,
                        );
                        return render_card(&card, &ctx);
                    }
                    let sent_age = msg
                        .status
                        .delivered_at()
                        .or(now)
                        .map(|ts| format_relative_age(ts, msg.created_at));
                    format_message_card(
                        &MessageCard {
                            prefix: &display.inbound_prefix,
                            peer_session: msg.from_session.as_str(),
                            thread_id: msg.thread_id.as_deref(),
                            id: msg.id.as_i64(),
                            sent_age: sent_age.as_deref(),
                            body: msg.body.as_deref().unwrap_or(""),
                        },
                        &ctx,
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n");
        }
        if let Some(ref rendered) = resp.rendered {
            return rendered.clone();
        }
    }

    if resp.broker_restarting {
        "Broker is restarting; wait interrupted.".to_owned()
    } else if resp.cancelled {
        "Wait cancelled.".to_owned()
    } else if resp.timed_out && timeout_seconds == 0 {
        "No unread messages.".to_owned()
    } else if resp.timed_out {
        "Timed out waiting for messages.".to_owned()
    } else {
        "No unread messages.".to_owned()
    }
}

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    session_id: Option<&str>,
    timeout_seconds: i64,
    secret: Option<&str>,
    json_output: bool,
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

    let creds = resolve_credentials_from_env(session_id, secret);
    let params = WaitForMessageParams {
        session_id: creds.session_id,
        timeout_seconds: Some(timeout_seconds),
        session_secret: creds.session_secret,
        vendor: None,
        workspace: None,
        description: None,
        mode: None,
    };

    let client = match BrokerClient::from_socket_addr(bind_addr, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let resp = match client.wait_for_message(&params).await {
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
    match (json_output, &resp.body) {
        (true, Ok(payload)) => match serde_json::to_string_pretty(payload) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("wait error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("wait error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            let target = detect_cli_render_target();
            let now = TimestampMs::new(now_unix_ms()).ok();
            println!(
                "{}",
                format_wait_response(
                    payload,
                    timeout_seconds,
                    &effective.config.display,
                    target,
                    now
                )
            );
        }
        (false, Err(api_err)) => {
            eprintln!("wait error (HTTP {}): {}", resp.status_code, api_err.error);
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
        BROKER_SYSTEM_SESSION_ID, DeliveryStatus, MessageId, RecipientStatus, SessionId,
        UnreadTimeoutAlertMeta,
    };
    use agentelegraph::protocol::mcp::WaitMessageItem;

    use super::*;

    #[test]
    fn format_wait_response_renders_inbound_cards_and_empty_states() {
        let display = agentelegraph::config::load_shipped_defaults()
            .unwrap()
            .config
            .display;
        let now = TimestampMs::new(1_700_000_005_000).unwrap();

        let empty_drain = WaitForMessageResponse {
            messages: Vec::new(),
            timed_out: true,
            cancelled: false,
            broker_restarting: false,
            echo_rendered: false,
            rendered: None,
            session_secret: None,
        };
        assert_eq!(
            format_wait_response(&empty_drain, 0, &display, RenderTarget::Plain, Some(now)),
            "No unread messages."
        );
        assert_eq!(
            format_wait_response(&empty_drain, 5, &display, RenderTarget::Plain, Some(now)),
            "Timed out waiting for messages."
        );

        let delivered = WaitForMessageResponse {
            messages: vec![WaitMessageItem {
                id: MessageId::new(7).unwrap(),
                from_session: SessionId::parse("peer-a").unwrap(),
                to_session: SessionId::parse("me").unwrap(),
                thread_id: Some("Status".to_owned()),
                body: Some("all green".to_owned()),
                metadata: BTreeMap::new(),
                status: DeliveryStatus::Delivered { at: now },
                created_at: TimestampMs::new(1_700_000_001_000).unwrap(),
                require_ack: false,
                ack_deadline_at_ms: None,
                delivery_attempts: 1,
            }],
            timed_out: false,
            cancelled: false,
            broker_restarting: false,
            echo_rendered: false,
            rendered: None,
            session_secret: None,
        };
        let rendered =
            format_wait_response(&delivered, 0, &display, RenderTarget::Plain, Some(now));
        assert!(rendered.contains("peer-a"));
        assert!(rendered.contains("all green"));

        let alert_delivered = WaitForMessageResponse {
            messages: vec![WaitMessageItem {
                id: MessageId::new(99).unwrap(),
                from_session: SessionId::parse(BROKER_SYSTEM_SESSION_ID).unwrap(),
                to_session: SessionId::parse("me").unwrap(),
                thread_id: Some("Release".to_owned()),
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
                status: DeliveryStatus::Delivered { at: now },
                created_at: TimestampMs::new(1_700_000_001_000).unwrap(),
                require_ack: false,
                ack_deadline_at_ms: None,
                delivery_attempts: 1,
            }],
            timed_out: false,
            cancelled: false,
            broker_restarting: false,
            echo_rendered: false,
            rendered: None,
            session_secret: None,
        };
        assert_eq!(
            format_wait_response(
                &alert_delivered,
                0,
                &display,
                RenderTarget::Plain,
                Some(now)
            ),
            "⏳ ❯ Unread after 5m: 🤖·reviewer  🧵·\"Release\"  🔖·42 (still pending, idle)"
        );
    }
}
