use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::{
    AGENT_CONTEXT_ENV_VARS, detect_render_target, render_example_exchange_with_width,
};
use agentelegraph::util::detect_terminal_width;

use crate::cli::PreviewFormatArg;

pub fn run(config_path: Option<&Path>, format: PreviewFormatArg) -> ExitCode {
    let effective = match load_from_environment(config_path, &FlagOverrides::default()) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let is_tty = std::io::stdout().is_terminal();
    let in_agent_context = AGENT_CONTEXT_ENV_VARS
        .iter()
        .any(|var| std::env::var_os(var).is_some_and(|v| !v.is_empty()));
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());

    let target = detect_render_target(format.into(), is_tty, in_agent_context, no_color);
    let terminal_width = detect_terminal_width(!in_agent_context);
    println!(
        "{}",
        render_example_exchange_with_width(&effective.config.display, target, terminal_width)
    );
    ExitCode::SUCCESS
}
