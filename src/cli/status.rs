use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::healthz::DEFAULT_STATUS_HEALTHZ_TIMEOUT_MS;

pub async fn run(config_path: Option<&Path>, flags: &FlagOverrides, json_output: bool) -> ExitCode {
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
