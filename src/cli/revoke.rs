//! Zero-LLM `agentelegraph revoke` CLI fast-path over `POST /messages/revoke`.

use std::path::Path;
use std::process::ExitCode;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::format_revoke_with_style;
use agentelegraph::protocol::http::RevokeMessageParams;

use super::credentials::{detect_cli_render_target, resolve_credentials_from_env};

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    message_id: i64,
    from: Option<&str>,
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

    let creds = resolve_credentials_from_env(from, secret);
    let params = RevokeMessageParams {
        message_id,
        from_session: creds.session_id,
        session_secret: creds.session_secret,
    };

    let client = match BrokerClient::from_socket_addr(bind_addr, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let resp = match client.revoke_message(&params).await {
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
                eprintln!("revoke error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("revoke error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            let target = detect_cli_render_target();
            println!(
                "{}",
                format_revoke_with_style(
                    payload.message.to_session.as_str(),
                    payload.message.id.as_i64(),
                    &effective.config.display,
                    target,
                )
            );
        }
        (false, Err(api_err)) => {
            eprintln!(
                "revoke error (HTTP {}): {}",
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
