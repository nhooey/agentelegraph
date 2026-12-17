use std::process::ExitCode;

use agentelegraph::config::{
    FlagOverrides, SHIPPED_DEFAULTS, SHIPPED_SCHEMA, load_from_environment,
};

use crate::cli::ConfigCommand;

pub fn run(action: ConfigCommand) -> ExitCode {
    match action {
        ConfigCommand::Schema => {
            print!("{SHIPPED_SCHEMA}");
            ExitCode::SUCCESS
        }
        ConfigCommand::PrintDefault => {
            print!("{SHIPPED_DEFAULTS}");
            ExitCode::SUCCESS
        }
        ConfigCommand::Show { overrides } => {
            let flags = FlagOverrides::from(&overrides);
            match load_from_environment(overrides.config.as_deref(), &flags)
                .and_then(|effective| effective.render_yaml())
            {
                Ok(rendered) => {
                    print!("{rendered}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("config error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        ConfigCommand::Check { overrides } => {
            let flags = FlagOverrides::from(&overrides);
            match load_from_environment(overrides.config.as_deref(), &flags) {
                Ok(_) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("config error: {err}");
                    ExitCode::from(2)
                }
            }
        }
    }
}
