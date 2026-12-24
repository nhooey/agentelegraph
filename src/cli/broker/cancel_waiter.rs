use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agentelegraph::config::FlagOverrides;
use agentelegraph::core::SessionId;
use agentelegraph::protocol::http::CancelTarget;
use agentelegraph::server::resolve_admin_token;

use super::credentials::resolve_credentials_from_env;
use super::{BrokerCliContext, open_broker_client, report_client_error};

const ENV_ADMIN_TOKEN: &str = "AGENTELEGRAPH_ADMIN_TOKEN";

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    session_id: Option<&str>,
    all: bool,
    explicit_secret: Option<&str>,
    explicit_admin_token: Option<&str>,
    json_output: bool,
) -> ExitCode {
    let BrokerCliContext { effective, client } = match open_broker_client(config_path, flags) {
        Ok(ctx) => ctx,
        Err(code) => return code,
    };

    let (target, session_secret, admin_token) = if all {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let token = explicit_admin_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                std::env::var(ENV_ADMIN_TOKEN)
                    .ok()
                    .map(|v| v.trim().to_owned())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                resolve_admin_token(&effective.config.server, home.as_deref())
                    .ok()
                    .flatten()
                    .map(|secret| secret.as_str().to_owned())
            });
        (CancelTarget::All, None, token)
    } else if let Some(raw_id) = session_id {
        let parsed = match SessionId::parse(raw_id) {
            Ok(id) => id,
            Err(err) => {
                eprintln!("cancel-waiter error: {err}");
                return ExitCode::FAILURE;
            }
        };
        let resolved = resolve_credentials_from_env(Some(parsed.as_str()), explicit_secret);
        (CancelTarget::Session(parsed), resolved.session_secret, None)
    } else {
        eprintln!("cancel-waiter error: pass <session_id> or --all");
        return ExitCode::FAILURE;
    };

    let resp = match client
        .cancel_waiters_with_auth(&target, session_secret.as_deref(), admin_token.as_deref())
        .await
    {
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
