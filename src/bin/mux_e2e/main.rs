#![forbid(unsafe_code)]

mod cli;
mod live_verify;
mod mock_peer;
mod mux_tmux;
mod reconcile;
mod state;
mod teardown;
mod verify;

use std::path::Path;
use std::process::ExitCode;

use clap::Parser;

use crate::cli::{Cli, CommandKind, DriverError, EXIT_OK, ParsedAction, RunConfig, resolve_cli};
use crate::mock_peer::run_interactive_peer;
use crate::reconcile::{cmd_apply, run_role_launch};
use crate::state::{
    build_plan, compute_desired_spec, observe_state, render_observe_human, render_plan_human,
    resolve_broker_bin_optional, to_pretty_json,
};
use crate::teardown::{cmd_run, cmd_teardown};
use crate::verify::cmd_verify;

async fn cmd_observe(cfg: &RunConfig, resolved_broker_bin: &Path) -> Result<u8, DriverError> {
    let desired = compute_desired_spec(cfg, resolved_broker_bin);
    let obs = observe_state(cfg, &desired).await;
    if cfg.json {
        println!("{}", to_pretty_json(&obs)?);
    } else {
        print!("{}", render_observe_human(&obs));
    }
    Ok(EXIT_OK)
}

async fn cmd_plan(cfg: &RunConfig, resolved_broker_bin: &Path) -> Result<u8, DriverError> {
    let desired = compute_desired_spec(cfg, resolved_broker_bin);
    let obs = observe_state(cfg, &desired).await;
    let plan = build_plan(&desired, &obs);
    if cfg.json {
        println!("{}", to_pretty_json(&plan)?);
    } else {
        print!("{}", render_plan_human(&plan, &cfg.checkpoints_raw));
    }
    Ok(EXIT_OK)
}

async fn run_command(cfg: RunConfig) -> Result<u8, DriverError> {
    let resolved_broker_bin = resolve_broker_bin_optional(cfg.broker_bin_opt.as_deref())?;
    match cfg.command {
        CommandKind::Plan => cmd_plan(&cfg, &resolved_broker_bin).await,
        CommandKind::Observe => cmd_observe(&cfg, &resolved_broker_bin).await,
        CommandKind::Apply => cmd_apply(&cfg, &resolved_broker_bin).await,
        CommandKind::Verify => cmd_verify(&cfg, &resolved_broker_bin).await,
        CommandKind::Teardown => cmd_teardown(&cfg).await,
        CommandKind::Run => cmd_run(&cfg, &resolved_broker_bin).await,
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let parsed = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = if err.exit_code() == 0 {
                EXIT_OK
            } else {
                crate::cli::EXIT_USAGE
            };
            let _ = err.print();
            return ExitCode::from(code);
        }
    };

    let action = match resolve_cli(parsed) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(err.exit_code());
        }
    };

    match action {
        ParsedAction::RoleLaunch(args) => ExitCode::from(run_role_launch(args)),
        ParsedAction::MockPeer(args) => ExitCode::from(run_interactive_peer(args).await),
        ParsedAction::Run(cfg) => match run_command(cfg).await {
            Ok(code) => ExitCode::from(code),
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(err.exit_code())
            }
        },
    }
}
