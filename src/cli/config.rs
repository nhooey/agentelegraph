use std::process::ExitCode;

use agentelegraph::config::{
    FlagOverrides, SHIPPED_DEFAULTS, SHIPPED_SCHEMA, load_from_environment,
};

use super::ConfigCommand;

pub fn run(action: ConfigCommand) -> ExitCode {
    match action {
        ConfigCommand::Schema => {
            print!("{SHIPPED_SCHEMA}");
            ExitCode::SUCCESS
        }
        ConfigCommand::Show { defaults: true, .. } => {
            print!("{SHIPPED_DEFAULTS}");
            ExitCode::SUCCESS
        }
        ConfigCommand::Show {
            overrides,
            defaults: false,
        } => {
            let flags = FlagOverrides::from(&overrides);
            match load_from_environment(overrides.config.as_deref(), &flags) {
                Ok(effective) => {
                    println!("{}", effective.render_with_provenance());
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("config error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}
