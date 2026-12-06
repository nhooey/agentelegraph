use std::path::Path;
use std::process::ExitCode;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::SessionId;
use agentelegraph::protocol::http::CancelTarget;

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    session_id: Option<&str>,
    all: bool,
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

    let target = if all {
        CancelTarget::All
    } else if let Some(raw_id) = session_id {
        match SessionId::parse(raw_id) {
            Ok(id) => CancelTarget::Session(id),
            Err(err) => {
                eprintln!("cancel-waiter error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        eprintln!("cancel-waiter error: pass <session_id> or --all");
        return ExitCode::FAILURE;
    };

    let client = match BrokerClient::from_socket_addr(bind_addr, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let resp = match client.cancel_waiters(&target).await {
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
                eprintln!("cancel-waiter error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("cancel-waiter error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            println!(
                "Cancelled {} parked wait_for_message listener(s).",
                payload.cancelled
            );
        }
        (false, Err(api_err)) => {
            eprintln!(
                "cancel-waiter error (HTTP {}): {}",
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
