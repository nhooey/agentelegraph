use std::path::Path;
use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::core::render_example_exchange_with_width;
use agentelegraph::util::{StdoutTerminalEnv, detect_terminal_width};

use crate::cli::PreviewFormatArg;

pub fn run(
    system_config: Option<&Path>,
    config_path: Option<&Path>,
    format: PreviewFormatArg,
) -> ExitCode {
    let flags = FlagOverrides {
        system_config: system_config.map(Path::to_path_buf),
        ..FlagOverrides::default()
    };
    let effective = match load_from_environment(config_path, &flags) {
        Ok(effective) => effective,
        Err(err) => {
            eprintln!("config error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let env = StdoutTerminalEnv::detect();
    let target = env.render_target(format.into());
    let terminal_width = detect_terminal_width(!env.in_agent_context);
    println!(
        "{}",
        render_example_exchange_with_width(&effective.config.display, target, terminal_width)
    );
    ExitCode::SUCCESS
}
