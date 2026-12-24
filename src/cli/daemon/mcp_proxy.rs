use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::hooks::antigravity::detect_agy_version;
use agentelegraph::proxy::state::ProxyRetryPolicy;
use agentelegraph::proxy::{ProxyEndpoint, ProxyRuntimeConfig, run_stdio_proxy};

use crate::cli::BrokerUrlArgs;

pub async fn run(broker: &BrokerUrlArgs, reconnect_timeout_seconds: Option<u64>) -> ExitCode {
    let mut flags = FlagOverrides::from(broker);
    flags.reconnect_timeout_seconds = reconnect_timeout_seconds;

    let effective = match load_from_environment(broker.config.as_deref(), &flags) {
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

    let endpoint = ProxyEndpoint::from_socket_addr(bind_addr, &effective.config.server.mcp_path);
    let retry_policy = ProxyRetryPolicy::from_config(&effective.config.proxy);
    let runtime_config =
        ProxyRuntimeConfig::from_startup(effective.config.display.clone(), detect_agy_version());

    match run_stdio_proxy(endpoint, retry_policy, runtime_config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("mcp-proxy error: {err}");
            ExitCode::FAILURE
        }
    }
}
