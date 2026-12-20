use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use agentelegraph::client::{BrokerClient, DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::protocol::http::MessageStatusResponse;

use super::credentials::resolve_credentials_from_env;

/// Parsed arguments for `agentelegraph status`.
#[derive(Debug, Clone, Default)]
pub struct StatusCliArgs {
    pub message_id: Option<i64>,
    pub from: Option<String>,
    pub secret: Option<String>,
    pub json: bool,
}

/// Renders a single-message [`MessageStatusResponse`] for human terminal output.
#[must_use]
pub fn format_message_status(resp: &MessageStatusResponse) -> String {
    let msg = &resp.message;
    let (delivery_state, delivered_at, revoked_at) = msg.status.to_parts();
    let mut lines = vec![
        format!("message_id: {}", msg.id),
        format!("from: {}", msg.from_session),
        format!("to: {}", msg.to_session),
    ];
    if let Some(ref thread_id) = msg.thread_id {
        lines.push(format!("thread_id: {thread_id}"));
    }
    lines.push(format!("state: {}", delivery_state.as_str()));
    lines.push(format!("created_at: {}", msg.created_at.as_i64()));
    if let Some(at) = delivered_at {
        lines.push(format!("delivered_at: {}", at.as_i64()));
    }
    if let Some(at) = revoked_at {
        lines.push(format!("revoked_at: {}", at.as_i64()));
    }
    lines.push(format!("ack_state: {}", msg.ack_state));
    if let Some(at) = msg.ack_updated_at_ms {
        lines.push(format!("ack_updated_at_ms: {}", at.as_i64()));
    }
    if let Some(ref note) = msg.ack_note {
        lines.push(format!("ack_note: {note}"));
    }
    if msg.require_ack {
        lines.push("require_ack: true".to_owned());
    }
    if let Some(timeout_secs) = msg.ack_timeout_seconds {
        lines.push(format!("ack_timeout_seconds: {timeout_secs}"));
    }
    if let Some(deadline_ms) = msg.ack_deadline_at_ms {
        lines.push(format!("ack_deadline_at_ms: {}", deadline_ms.as_i64()));
    }
    if msg.delivery_attempts > 0 || msg.require_ack {
        lines.push(format!("delivery_attempts: {}", msg.delivery_attempts));
    }
    if msg.require_ack || msg.ack_expired {
        lines.push(format!("ack_expired: {}", msg.ack_expired));
    }
    lines.join("\n")
}

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    args: &StatusCliArgs,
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
    let client = match BrokerClient::from_socket_addr(
        bind_addr,
        Duration::from_millis(DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS),
    ) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    match args.message_id {
        Some(message_id) => run_message_status(&client, message_id, args).await,
        None => run_broker_health(&client, args.json).await,
    }
}

async fn run_broker_health(client: &BrokerClient, json_output: bool) -> ExitCode {
    let reply = match client.healthz().await {
        Ok(reply) => reply,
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

    if json_output {
        match serde_json::to_string_pretty(&reply.body) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("status error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("status: {}", reply.body.status);
        println!("endpoint: {}", reply.url);
        if let Some(version) = &reply.body.version {
            println!("version: {version}");
        }
        if let Some(sessions) = reply.body.active_sessions {
            println!("active_sessions: {sessions}");
        }
        if let Some(pending) = reply.body.pending_messages {
            println!("pending_messages: {pending}");
        }
        if let Some(subscribers) = reply.body.channel_subscribers {
            println!("channel_subscribers: {subscribers}");
        }
        if let Some(error) = &reply.body.error {
            println!("error: {error}");
        }
    }

    if (200..300).contains(&reply.status_code) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn run_message_status(
    client: &BrokerClient,
    message_id: i64,
    args: &StatusCliArgs,
) -> ExitCode {
    let creds = resolve_credentials_from_env(args.from.as_deref(), args.secret.as_deref());
    let resp = match client
        .get_message(
            creds.session_id.as_deref(),
            creds.session_secret.as_deref(),
            message_id,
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
                eprintln!("status error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("status error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            println!("{}", format_message_status(payload));
        }
        (false, Err(api_err)) => {
            eprintln!(
                "status error (HTTP {}): {}",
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
        AckState, DeliveryStatus, MessageId, MessageRecord, SessionId, TimestampMs,
    };

    use super::*;

    #[test]
    fn format_message_status_prints_delivery_and_ack_fields() {
        let created = TimestampMs::new(1_000).unwrap();
        let delivered = TimestampMs::new(1_500).unwrap();
        let acked = TimestampMs::new(2_000).unwrap();
        let resp = MessageStatusResponse {
            message: MessageRecord {
                id: MessageId::new(9).unwrap(),
                from_session: SessionId::parse("hank").unwrap(),
                to_session: SessionId::parse("agnes").unwrap(),
                thread_id: Some("Release".to_owned()),
                idempotency_key: None,
                body: "ship it".to_owned(),
                metadata: BTreeMap::new(),
                status: DeliveryStatus::Delivered { at: delivered },
                created_at: created,
                ack_state: AckState::Finished,
                ack_updated_at_ms: Some(acked),
                ack_note: Some("all checks green".to_owned()),
                require_ack: true,
                ack_timeout_seconds: Some(60),
                ack_deadline_at_ms: Some(TimestampMs::new(61_500).unwrap()),
                delivery_attempts: 2,
                ack_expired: false,
                unread_alert_at: None,
                unread_alert_sent_at: None,
            },
        };
        let rendered = format_message_status(&resp);
        assert!(rendered.contains("message_id: 9"));
        assert!(rendered.contains("from: hank"));
        assert!(rendered.contains("to: agnes"));
        assert!(rendered.contains("thread_id: Release"));
        assert!(rendered.contains("state: delivered"));
        assert!(rendered.contains("delivered_at: 1500"));
        assert!(rendered.contains("ack_state: finished"));
        assert!(rendered.contains("ack_updated_at_ms: 2000"));
        assert!(rendered.contains("ack_note: all checks green"));
        assert!(rendered.contains("require_ack: true"));
        assert!(rendered.contains("ack_timeout_seconds: 60"));
        assert!(rendered.contains("ack_deadline_at_ms: 61500"));
        assert!(rendered.contains("delivery_attempts: 2"));
        assert!(rendered.contains("ack_expired: false"));
    }
}
