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

use agentelegraph::client::{BrokerClient, BrokerClientError, DEFAULT_CLIENT_TIMEOUT};
use agentelegraph::config::{EffectiveConfig, FlagOverrides, load_from_environment};

pub(super) struct BrokerCliContext {
    pub(super) effective: EffectiveConfig,
    pub(super) client: BrokerClient,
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
