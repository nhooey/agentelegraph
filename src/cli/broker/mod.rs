//! Broker-facing CLI subcommands (`query`, `unread`, `activity`, `send`, `wait`, `revoke`, `ack`, `messages`, `status`, `cancel-waiter`).

pub(super) mod ack;
pub(super) mod activity;
pub(super) mod cancel_waiter;
pub(super) mod credentials;
pub(super) mod messages;
pub(super) mod query;
pub(super) mod revoke;
pub(super) mod send;
pub(super) mod status;
pub(super) mod wait;

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use serde::Serialize;

use agentelegraph::client::{
    BrokerClient, BrokerClientError, BrokerResponse, DEFAULT_CLIENT_TIMEOUT,
};
use agentelegraph::config::{EffectiveConfig, FlagOverrides, load_from_environment};
use agentelegraph::core::{
    CallerAwareness, CommandEnvelope, DisplayFormat, append_awareness_footer,
};

pub(super) struct BrokerCliContext {
    pub(super) effective: EffectiveConfig,
    pub(super) client: BrokerClient,
}

/// Formatting options for [`emit_broker_response`].
pub(super) struct EmitOptions<'a> {
    pub(super) command: &'static str,
    pub(super) json: bool,
    pub(super) display: Option<&'a DisplayFormat>,
    pub(super) awareness: Option<&'a CallerAwareness>,
    pub(super) error_hint: Option<&'a str>,
}

/// Unified response emitter for broker CLI subcommands.
///
/// Handles `--json` serialization (for both 2xx payloads and API error envelopes), human
/// rendering with optional piggybacked `caller_awareness` footers, HTTP error formatting, and
/// process exit codes.
pub(super) fn emit_broker_response<T, F>(
    resp: &BrokerResponse<T>,
    options: &EmitOptions<'_>,
    render_human: F,
) -> ExitCode
where
    T: Serialize,
    F: FnOnce(&T) -> String,
{
    let success = resp.is_success();
    match (options.json, &resp.body) {
        (true, Ok(payload)) => match serde_json::to_string_pretty(payload) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("{} error: failed to format JSON: {err}", options.command);
                return ExitCode::FAILURE;
            }
        },
        (true, Err(api_err)) => match serde_json::to_string_pretty(api_err) {
            Ok(rendered) => println!("{rendered}"),
            Err(err) => {
                eprintln!("{} error: failed to format JSON: {err}", options.command);
                return ExitCode::FAILURE;
            }
        },
        (false, Ok(payload)) => {
            let base = render_human(payload);
            let rendered = match (options.display, options.awareness) {
                (Some(display), Some(awareness)) => {
                    append_awareness_footer(&base, Some(awareness), display)
                }
                _ => base,
            };
            println!("{rendered}");
        }
        (false, Err(api_err)) => {
            eprintln!(
                "{} error (HTTP {}): {}",
                options.command, resp.status_code, api_err.error
            );
            if let Some(hint) = options.error_hint {
                eprintln!("{hint}");
            }
        }
    }

    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Convenience wrapper around [`emit_broker_response`] for `CommandEnvelope<T>` endpoints,
/// automatically wiring `caller_awareness` footers in human mode while preserving the full
/// flattened envelope in `--json` mode.
pub(super) fn emit_broker_envelope<T, F>(
    resp: &BrokerResponse<CommandEnvelope<T>>,
    command: &'static str,
    json: bool,
    display: &DisplayFormat,
    error_hint: Option<&str>,
    render_human: F,
) -> ExitCode
where
    T: Serialize,
    F: FnOnce(&T) -> String,
{
    let awareness = resp
        .body
        .as_ref()
        .ok()
        .and_then(|envelope| envelope.caller_awareness.as_ref());
    emit_broker_response(
        resp,
        &EmitOptions {
            command,
            json,
            display: Some(display),
            awareness,
            error_hint,
        },
        |envelope| render_human(&envelope.data),
    )
}

pub(super) fn open_broker_client(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
) -> Result<BrokerCliContext, ExitCode> {
    open_broker_client_with_timeout(config_path, flags, DEFAULT_CLIENT_TIMEOUT)
}

pub(super) fn open_broker_client_with_timeout(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    timeout: Duration,
) -> Result<BrokerCliContext, ExitCode> {
    let effective = match load_from_environment(config_path, flags) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return Err(ExitCode::FAILURE);
        }
    };
    let bind_addr = match effective.config.bind_addr() {
        Ok(addr) => addr,
        Err(err) => {
            eprintln!("config error: {err}");
            return Err(ExitCode::FAILURE);
        }
    };
    let client = match BrokerClient::from_socket_addr(bind_addr, timeout) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("{err}");
            return Err(ExitCode::FAILURE);
        }
    };
    Ok(BrokerCliContext { effective, client })
}

pub(super) fn report_client_error(err: &BrokerClientError) -> ExitCode {
    eprintln!("{err}");
    if err.is_connectivity_error() {
        eprintln!("hint: start the broker with `agentelegraph serve` (or pass --host/--port)");
    }
    ExitCode::FAILURE
}
