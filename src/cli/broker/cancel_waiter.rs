use std::path::Path;
use std::process::ExitCode;

use agentelegraph::config::FlagOverrides;
use agentelegraph::core::SessionId;
use agentelegraph::protocol::http::CancelTarget;

use super::{BrokerCliContext, open_broker_client, report_client_error};

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    session_id: Option<&str>,
    all: bool,
    json_output: bool,
) -> ExitCode {
    let BrokerCliContext { client, .. } = match open_broker_client(config_path, flags) {
        Ok(ctx) => ctx,
        Err(code) => return code,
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

    let resp = match client.cancel_waiters(&target).await {
        Ok(resp) => resp,
        Err(err) => return report_client_error(&err),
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
            println!("Cancelled {} parked wait listener(s).", payload.cancelled);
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
