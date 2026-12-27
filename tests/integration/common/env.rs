use std::process::Command;

use tokio::process::Command as TokioCommand;

/// Multiplexer environment variables scrubbed from spawned `agentelegraph` test
/// processes so running `cargo test` inside a live `cmux` or `tmux` session never
/// renames or mutates the developer's active tab or window via `sync_mux_title`.
pub(crate) const SCRUBBED_MUX_ENV_VARS: [&str; 6] = [
    "CMUX_SURFACE_ID",
    "CMUX_WORKSPACE_ID",
    "CMUX_TAB_ID",
    "CMUX_SOCKET_PATH",
    "TMUX",
    "TMUX_PANE",
];

pub(crate) const ENV_LAUNCH_SYNC_MUX_TITLE: &str = "AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE";

pub(crate) fn broker_bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

/// Scrubs live multiplexer environment variables (`CMUX_*`, `TMUX*`) and disables
/// `launch.sync_mux_title` on a synchronous [`Command`].
pub(crate) fn scrub_mux_env(cmd: &mut Command) -> &mut Command {
    for key in SCRUBBED_MUX_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env(ENV_LAUNCH_SYNC_MUX_TITLE, "false")
}

/// Scrubs live multiplexer environment variables (`CMUX_*`, `TMUX*`) and disables
/// `launch.sync_mux_title` on an async [`TokioCommand`].
pub(crate) fn scrub_mux_env_tokio(cmd: &mut TokioCommand) -> &mut TokioCommand {
    for key in SCRUBBED_MUX_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env(ENV_LAUNCH_SYNC_MUX_TITLE, "false")
}

/// Builds an isolated synchronous `agentelegraph` [`Command`].
pub(crate) fn agentelegraph_cmd() -> Command {
    let mut cmd = Command::new(broker_bin_path());
    scrub_mux_env(&mut cmd);
    cmd
}

/// Builds an isolated async `agentelegraph` [`TokioCommand`].
pub(crate) fn agentelegraph_tokio_cmd() -> TokioCommand {
    let mut cmd = TokioCommand::new(broker_bin_path());
    scrub_mux_env_tokio(&mut cmd);
    cmd
}

/// Builds an isolated `agentelegraph` PTY [`portable_pty::CommandBuilder`].
#[cfg(unix)]
pub(crate) fn agentelegraph_pty_cmd() -> portable_pty::CommandBuilder {
    let mut cmd = portable_pty::CommandBuilder::new(broker_bin_path());
    for key in SCRUBBED_MUX_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env(ENV_LAUNCH_SYNC_MUX_TITLE, "false");
    cmd
}
