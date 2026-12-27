use std::path::PathBuf;
use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::setup::{
    McpTransportMode, SetupClient, SetupPlanInput, apply_plan, detect_installed_clients,
    is_temporary_build_path, launchd_plist_path, plan_setup_from_disk,
};
use agentelegraph::util::shell_quote;

use crate::cli::BrokerUrlArgs;

pub fn run(
    broker: &BrokerUrlArgs,
    dry_run: bool,
    clients: Option<Vec<SetupClient>>,
    service: bool,
    direct_http: bool,
) -> ExitCode {
    let flags = FlagOverrides::from(broker);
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
    let broker_url = format!("http://{bind_addr}{}", effective.config.server.mcp_path);

    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("setup error: HOME is not set");
        return ExitCode::FAILURE;
    };
    let bin_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("setup error: failed to resolve current executable: {err}");
            return ExitCode::FAILURE;
        }
    };
    if is_temporary_build_path(&bin_path) {
        eprintln!(
            "warning: current executable ({}) looks like a temporary target/debug/ build path; install a stable binary before running setup",
            bin_path.display()
        );
    }
    if service && !cfg!(target_os = "macos") {
        eprintln!(
            "warning: --service generates a macOS launchd plist, which is not used on this OS"
        );
    }
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let selected = clients.unwrap_or_else(|| {
        detect_installed_clients(
            std::env::var_os("PATH").as_deref(),
            &home,
            xdg_config_home.as_deref(),
        )
    });
    if direct_http && selected.contains(&SetupClient::ClaudeDesktop) {
        eprintln!(
            "warning: Claude Desktop only supports stdio MCP servers; writing `agentelegraph mcp-proxy` instead of --direct-http for claude-desktop"
        );
    }
    let transport = if direct_http {
        McpTransportMode::DirectHttp
    } else {
        McpTransportMode::StdioProxy
    };
    let files = match plan_setup_from_disk(&SetupPlanInput {
        clients: &selected,
        install_service: service,
        home_dir: &home,
        xdg_config_home: xdg_config_home.as_deref(),
        bin_path: &bin_path,
        broker_url: &broker_url,
        config_path: broker.config.as_deref(),
        transport,
    }) {
        Ok(files) => files,
        Err(err) => {
            if let Some(source) = std::error::Error::source(&err) {
                eprintln!("setup error: {err}: {source}");
            } else {
                eprintln!("setup error: {err}");
            }
            return ExitCode::FAILURE;
        }
    };
    if files.is_empty() {
        println!(
            "No clients detected or selected; pass --clients claude,claude-desktop,agy,codex,opencode or --service."
        );
        return ExitCode::SUCCESS;
    }
    for file in &files {
        let verb = if dry_run { "would write" } else { "write" };
        println!("{verb}: {}", file.path.display());
    }
    match apply_plan(&files, dry_run) {
        Ok(()) => {
            if service && !dry_run && cfg!(target_os = "macos") {
                let plist_path = launchd_plist_path(&home);
                println!(
                    "Next step: load the launchd agent with:\n  launchctl bootstrap gui/$(id -u) {}",
                    shell_quote(&plist_path.display().to_string())
                );
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("setup error: {err}");
            ExitCode::FAILURE
        }
    }
}
