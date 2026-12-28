use std::path::PathBuf;
use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::setup::{
    McpTransportMode, SetupClient, SetupPlanInput, apply_plan, detect_installed_clients,
    direct_http_fallback_notices, is_temporary_build_path, launchd_plist_path,
    plan_setup_from_disk, supported_client_cli_names,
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
    let transport = if direct_http {
        McpTransportMode::DirectHttp
    } else {
        McpTransportMode::StdioProxy
    };
    for notice in direct_http_fallback_notices(&selected, transport) {
        eprintln!("{notice}");
    }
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
        println!("{}", empty_selection_help_message());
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

fn empty_selection_help_message() -> String {
    format!(
        "No clients detected or selected; pass --clients {} or --service.",
        supported_client_cli_names().join(",")
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeSet;

    use clap::ValueEnum;

    use super::*;
    use crate::cli::args::SetupClientArg;

    #[test]
    fn empty_selection_help_message_lists_supported_clients() {
        assert_eq!(
            empty_selection_help_message(),
            "No clients detected or selected; pass --clients agents-window,agy,claude,claude-desktop,codex,grok,opencode or --service."
        );
    }

    #[test]
    fn setup_client_arg_variants_match_supported_client_cli_names() {
        let arg_names: BTreeSet<String> = SetupClientArg::value_variants()
            .iter()
            .map(|variant| {
                variant
                    .to_possible_value()
                    .expect("SetupClientArg variant must have a CLI name")
                    .get_name()
                    .to_owned()
            })
            .collect();
        let registry_names: BTreeSet<String> = supported_client_cli_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(arg_names, registry_names);

        for variant in SetupClientArg::value_variants() {
            let expected = variant
                .to_possible_value()
                .expect("SetupClientArg variant must have a CLI name")
                .get_name()
                .to_owned();
            assert_eq!(SetupClient::from(*variant).cli_name(), expected);
        }
    }
}
