//! Operator `agentelegraph activity` CLI subcommand over `GET /activity`.

use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

use agentelegraph::client::{BrokerClient, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::{RenderTarget, format_activity_snapshot};
use agentelegraph::protocol::http::ActivityQueryParams;

/// Parsed arguments for `agentelegraph activity`.
#[derive(Debug, Clone, Default)]
pub struct ActivityCliArgs {
    pub window_seconds: Option<u64>,
    pub waiting_only: bool,
    pub limit: Option<usize>,
    pub json: bool,
}

fn detect_table_render_target() -> RenderTarget {
    let is_tty = std::io::stdout().is_terminal();
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    RenderTarget::Terminal {
        color: is_tty && !no_color,
    }
}

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    args: &ActivityCliArgs,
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
    let client = match BrokerClient::from_socket_addr(bind_addr, DEFAULT_CLIENT_TIMEOUT) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let query = ActivityQueryParams {
        window_seconds: args.window_seconds,
        waiting_only: args.waiting_only.then_some(true),
        limit: args.limit,
    };

    let resp = match client.activity(&query).await {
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
                eprintln!("activity error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("activity error: failed to format JSON: {err}");
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            let target = detect_table_render_target();
            println!("{}", format_activity_snapshot(payload, target));
        }
        (false, Err(api_err)) => {
            eprintln!(
                "activity error (HTTP {}): {}",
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
