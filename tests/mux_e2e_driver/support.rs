#![allow(dead_code)]

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

pub(crate) fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub(crate) fn fixtures_dir() -> PathBuf {
    repo_root().join("tests").join("fixtures")
}

pub(crate) fn driver_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_agentelegraph-mux-e2e"))
}

pub(crate) fn broker_bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agentelegraph")
}

/// Multiplexer environment variables scrubbed from spawned test processes so
/// running `cargo test` inside a live `cmux` or `tmux` session never renames
/// or mutates the developer's active tab or window.
const SCRUBBED_MUX_ENV_VARS: [&str; 6] = [
    "CMUX_SURFACE_ID",
    "CMUX_WORKSPACE_ID",
    "CMUX_TAB_ID",
    "CMUX_SOCKET_PATH",
    "TMUX",
    "TMUX_PANE",
];

pub(crate) const ENV_LAUNCH_SYNC_MUX_TITLE: &str = "AGENTELEGRAPH__LAUNCH__SYNC_MUX_TITLE";

pub(crate) fn scrub_mux_env(cmd: &mut Command) -> &mut Command {
    for key in SCRUBBED_MUX_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env(ENV_LAUNCH_SYNC_MUX_TITLE, "false")
}

pub(crate) fn run_driver(args: &[&str]) -> Output {
    let mut cmd = Command::new(driver_path());
    scrub_mux_env(&mut cmd)
        .args(args)
        .output()
        .expect("failed to execute agentelegraph-mux-e2e")
}

pub(crate) fn parse_json_stdout(output: &Output, label: &str) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{label} failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("{label} emitted invalid JSON: {err}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    })
}

pub(crate) fn required_tools_present() -> bool {
    ["tmux", "git"].iter().all(|tool| {
        Command::new("sh")
            .args(["-c", &format!("command -v {tool} >/dev/null 2>&1")])
            .status()
            .is_ok_and(|s| s.success())
    })
}

pub(crate) struct MuxRunGuard {
    pub(crate) run_id: String,
    pub(crate) state_dir: String,
    pub(crate) active: bool,
}

impl Drop for MuxRunGuard {
    fn drop(&mut self) {
        if self.active {
            let mut cmd = Command::new(driver_path());
            let _ = scrub_mux_env(&mut cmd)
                .args([
                    "teardown",
                    "--backend",
                    "tmux",
                    "--run-id",
                    &self.run_id,
                    "--state-dir",
                    &self.state_dir,
                ])
                .output();
        }
    }
}

pub(crate) struct TmuxServerGuard {
    pub(crate) socket: String,
    pub(crate) broker_child: Option<std::process::Child>,
}

impl Drop for TmuxServerGuard {
    fn drop(&mut self) {
        let mut cmd = Command::new("tmux");
        let _ = scrub_mux_env(&mut cmd)
            .args(["-L", &self.socket, "kill-server"])
            .output();
        if let Some(ref mut child) = self.broker_child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
