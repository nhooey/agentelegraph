//! Zero-LLM `agentelegraph ack` CLI fast-path over `POST /messages/{id}/status`.

use std::path::Path;
use std::process::ExitCode;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::AckStatus;
use agentelegraph::protocol::http::{AckMessageParams, AckMessageResponse};

use super::credentials::resolve_credentials_from_env;

/// Parsed arguments for `agentelegraph ack`.
#[derive(Debug, Clone)]
pub struct AckCliArgs {
    pub message_id: i64,
    pub status: AckStatus,
    pub note: Option<String>,
    pub from: Option<String>,
    pub secret: Option<String>,
    pub json: bool,
}

/// Renders an [`AckMessageResponse`] for human terminal output.
#[must_use]
pub fn format_ack_response(resp: &AckMessageResponse) -> String {
    let msg = &resp.message;
    let base = format!(
        "Acknowledged message #{} as {} (delivery: {})",
        msg.id,
        msg.ack_state,
        msg.status.state().as_str(),
    );
    match msg.ack_note.as_deref() {
        Some(note) => format!("{base} — {note}"),
        None => base,
    }
}

pub async fn run(config_path: Option<&Path>, flags: &FlagOverrides, args: &AckCliArgs) -> ExitCode {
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
    let params = AckMessageParams {
        message_id: args.message_id,
        status: args.status,
        note: args.note.clone(),
        session_id: creds.session_id,
        session_secret: creds.session_secret,
    };

    let client = match BrokerClient::from_socket_addr(bind_addr, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let resp = match client.ack_message(&params).await {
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
                eprintln!("ack error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("ack error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            println!("{}", format_ack_response(payload));
        }
        (false, Err(api_err)) => {
            eprintln!("ack error (HTTP {}): {}", resp.status_code, api_err.error);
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
    fn format_ack_response_renders_state_and_optional_note() {
        let now = TimestampMs::new(1_700_000_000_000).unwrap();
        let base = MessageRecord {
            id: MessageId::new(14).unwrap(),
            from_session: SessionId::parse("hank").unwrap(),
            to_session: SessionId::parse("agnes").unwrap(),
            thread_id: Some("Deploy".to_owned()),
            idempotency_key: None,
            body: "run checks".to_owned(),
            metadata: BTreeMap::new(),
            status: DeliveryStatus::Delivered { at: now },
            created_at: now,
            ack_state: AckState::Started,
            ack_updated_at_ms: Some(now),
            ack_note: None,
            require_ack: false,
            ack_timeout_seconds: None,
            ack_deadline_at_ms: None,
            delivery_attempts: 1,
            ack_expired: false,
            unread_alert_at: None,
            unread_alert_sent_at: None,
        };
        assert_eq!(
            format_ack_response(&AckMessageResponse {
                message: base.clone(),
            }),
            "Acknowledged message #14 as started (delivery: delivered)"
        );

        let with_note = MessageRecord {
            ack_state: AckState::Failed,
            ack_note: Some("missing dependency".to_owned()),
            ..base
        };
        assert_eq!(
            format_ack_response(&AckMessageResponse { message: with_note }),
            "Acknowledged message #14 as failed (delivery: delivered) — missing dependency"
        );
    }
}
