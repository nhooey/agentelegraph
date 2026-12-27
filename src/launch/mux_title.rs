//! Best-effort multiplexer and terminal tab-title synchronization.
//!
//! Priority order:
//! 1. `tmux` (`$TMUX` set): `tmux rename-window -t <TMUX_PANE> -- <title>`
//!    when `$TMUX_PANE` is set, or `tmux rename-window -- <title>` otherwise.
//! 2. Standalone terminal fallback: OSC 2 (`\x1b]2;<title>\x07`) written to `/dev/tty`.

use std::time::{Duration, Instant};

use crate::config::{FlagOverrides, LaunchConfig, load_from_environment};

/// Environment variable set inside a `tmux` session.
pub const ENV_TMUX: &str = "TMUX";
/// Environment variable identifying the active `tmux` pane (e.g. `%0`).
pub const ENV_TMUX_PANE: &str = "TMUX_PANE";
/// Default wall-clock budget for each best-effort `tmux` title-sync subprocess.
pub const DEFAULT_MUX_COMMAND_TIMEOUT: Duration = Duration::from_millis(500);
const MUX_COMMAND_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Snapshot of multiplexer environment variables used to choose a title-sync target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MuxEnv {
    pub tmux: Option<String>,
    pub tmux_pane: Option<String>,
}

impl MuxEnv {
    /// Captures multiplexer environment variables using an injectable lookup function.
    #[must_use]
    pub fn from_lookup<F>(lookup: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let read = |key: &str| {
            lookup(key)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        Self {
            tmux: read(ENV_TMUX),
            tmux_pane: read(ENV_TMUX_PANE),
        }
    }

    /// Captures multiplexer environment variables from the current process environment.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }
}

/// Configuration knobs governing multiplexer title synchronization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxTitleOptions {
    pub sync_mux_title: bool,
}

impl Default for MuxTitleOptions {
    fn default() -> Self {
        Self {
            sync_mux_title: true,
        }
    }
}

impl From<&LaunchConfig> for MuxTitleOptions {
    fn from(config: &LaunchConfig) -> Self {
        Self {
            sync_mux_title: config.sync_mux_title,
        }
    }
}

/// Concrete external command planned for a multiplexer title update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MuxCommand {
    pub program: String,
    pub args: Vec<String>,
}

/// Pure title-sync action planned from a title, multiplexer environment, and options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuxTitleAction {
    /// Execute one or more multiplexer commands in order.
    RunCommands(Vec<MuxCommand>),
    /// Write an OSC 2 terminal title escape sequence (`\x1b]2;<title>\x07`) to `/dev/tty`.
    WriteOsc2(String),
}

/// Formats an OSC 2 terminal title sequence (`\x1b]2;<title>\x07`), stripping control
/// characters from `title` so untrusted text cannot inject escape sequences.
#[must_use]
pub fn format_osc2_sequence(title: &str) -> String {
    let sanitized: String = title.chars().filter(|ch| !ch.is_control()).collect();
    format!("\x1b]2;{sanitized}\x07")
}

/// Plans the multiplexer or terminal title update for `title` under `env` and `options`.
///
/// Returns `None` when `options.sync_mux_title` is `false` or when `title` is blank.
#[must_use]
pub fn plan_mux_title_sync(
    title: &str,
    env: &MuxEnv,
    options: MuxTitleOptions,
) -> Option<MuxTitleAction> {
    if !options.sync_mux_title {
        return None;
    }
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }

    if env
        .tmux
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
    {
        let mut args = vec!["rename-window".to_owned()];
        if let Some(pane) = env
            .tmux_pane
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            args.push("-t".to_owned());
            args.push(pane.to_owned());
        }
        args.push("--".to_owned());
        args.push(trimmed.to_owned());
        return Some(MuxTitleAction::RunCommands(vec![MuxCommand {
            program: "tmux".to_owned(),
            args,
        }]));
    }

    Some(MuxTitleAction::WriteOsc2(format_osc2_sequence(trimmed)))
}

/// Effect boundary for executing multiplexer title updates.
pub trait MuxTitleSink {
    fn run_command(&mut self, command: &MuxCommand) -> Result<(), std::io::Error>;
    fn write_osc2(&mut self, sequence: &str) -> Result<(), std::io::Error>;
}

/// Executes `action` against `sink`, ignoring all I/O or subprocess errors so title sync
/// remains strictly best-effort.
pub fn apply_mux_title_action<S: MuxTitleSink>(action: &MuxTitleAction, sink: &mut S) {
    match action {
        MuxTitleAction::RunCommands(commands) => {
            for command in commands {
                let started = Instant::now();
                match sink.run_command(command) {
                    Ok(()) => {
                        tracing::debug!(
                            program = %command.program,
                            elapsed_ms = started.elapsed().as_millis(),
                            "best-effort mux title command succeeded"
                        );
                    }
                    Err(err) => {
                        tracing::debug!(
                            program = %command.program,
                            elapsed_ms = started.elapsed().as_millis(),
                            error = %err,
                            "best-effort mux title command failed"
                        );
                    }
                }
            }
        }
        MuxTitleAction::WriteOsc2(sequence) => {
            let started = Instant::now();
            match sink.write_osc2(sequence) {
                Ok(()) => {
                    tracing::debug!(
                        elapsed_ms = started.elapsed().as_millis(),
                        "best-effort OSC 2 title write succeeded"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        elapsed_ms = started.elapsed().as_millis(),
                        error = %err,
                        "best-effort OSC 2 title write failed"
                    );
                }
            }
        }
    }
}

/// Production [`MuxTitleSink`] that runs `tmux` with null stdio under a bounded
/// wall-clock timeout or writes OSC 2 sequences to `/dev/tty`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemMuxTitleSink {
    command_timeout: Duration,
}

impl Default for SystemMuxTitleSink {
    fn default() -> Self {
        Self {
            command_timeout: DEFAULT_MUX_COMMAND_TIMEOUT,
        }
    }
}

impl SystemMuxTitleSink {
    /// Creates a [`SystemMuxTitleSink`] with a custom per-command timeout.
    #[must_use]
    pub const fn with_timeout(command_timeout: Duration) -> Self {
        Self { command_timeout }
    }

    /// Returns the configured per-command timeout.
    #[must_use]
    pub const fn command_timeout(&self) -> Duration {
        self.command_timeout
    }
}

impl MuxTitleSink for SystemMuxTitleSink {
    fn run_command(&mut self, command: &MuxCommand) -> Result<(), std::io::Error> {
        let mut child = std::process::Command::new(&command.program)
            .args(&command.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;

        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(std::io::Error::other(format!(
                        "{} exited with status {status}",
                        command.program
                    )))
                };
            }

            let elapsed = started.elapsed();
            if elapsed >= self.command_timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "{} timed out after {}ms",
                        command.program,
                        self.command_timeout.as_millis()
                    ),
                ));
            }

            let remaining = self.command_timeout.saturating_sub(elapsed);
            // Synchronous child-process wait loop outside Tokio; blocks only this short poll step.
            #[allow(clippy::disallowed_methods)]
            std::thread::sleep(MUX_COMMAND_POLL_INTERVAL.min(remaining));
        }
    }

    fn write_osc2(&mut self, sequence: &str) -> Result<(), std::io::Error> {
        write_osc2_to_tty(sequence)
    }
}

#[cfg(unix)]
fn write_osc2_to_tty(sequence: &str) -> Result<(), std::io::Error> {
    use std::io::Write;
    let mut tty = std::fs::OpenOptions::new().write(true).open("/dev/tty")?;
    tty.write_all(sequence.as_bytes())?;
    tty.flush()
}

#[cfg(not(unix))]
fn write_osc2_to_tty(_sequence: &str) -> Result<(), std::io::Error> {
    Ok(())
}

/// Plans and executes a best-effort multiplexer title update using an explicit
/// environment snapshot, options, and sink.
pub fn sync_mux_title_with<S: MuxTitleSink>(
    title: &str,
    env: &MuxEnv,
    options: MuxTitleOptions,
    sink: &mut S,
) {
    if let Some(action) = plan_mux_title_sync(title, env, options) {
        apply_mux_title_action(&action, sink);
    }
}

/// Best-effort multiplexer title sync using the process environment and explicit `options`.
pub fn sync_mux_title(title: &str, options: MuxTitleOptions) {
    let env = MuxEnv::from_env();
    let mut sink = SystemMuxTitleSink::default();
    sync_mux_title_with(title, &env, options, &mut sink);
}

/// Best-effort multiplexer title sync using the process environment and effective
/// `launch` configuration (falling back to defaults if configuration loading fails).
pub fn sync_mux_title_from_env(title: &str) {
    let options = load_from_environment(None, &FlagOverrides::default())
        .map(|effective| MuxTitleOptions::from(&effective.config.launch))
        .unwrap_or_default();
    sync_mux_title(title, options);
}

async fn run_command_async(
    command: &MuxCommand,
    command_timeout: Duration,
) -> Result<(), std::io::Error> {
    let mut child = tokio::process::Command::new(&command.program)
        .args(&command.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;

    match tokio::time::timeout(command_timeout, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(std::io::Error::other(format!(
            "{} exited with status {status}",
            command.program
        ))),
        Ok(Err(err)) => Err(err),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "{} timed out after {}ms",
                    command.program,
                    command_timeout.as_millis()
                ),
            ))
        }
    }
}

async fn write_osc2_async(sequence: String) -> Result<(), std::io::Error> {
    tokio::task::spawn_blocking(move || write_osc2_to_tty(&sequence))
        .await
        .map_err(std::io::Error::other)?
}

/// Executes `action` asynchronously using `tokio::process::Command` (with bounded
/// `tokio::time::timeout`) and `tokio::task::spawn_blocking` for `/dev/tty`, ignoring
/// all I/O or subprocess errors so title sync remains strictly best-effort and never
/// blocks Tokio runtime worker threads.
pub async fn apply_mux_title_action_async(action: &MuxTitleAction, command_timeout: Duration) {
    match action {
        MuxTitleAction::RunCommands(commands) => {
            for command in commands {
                let started = Instant::now();
                match run_command_async(command, command_timeout).await {
                    Ok(()) => {
                        tracing::debug!(
                            program = %command.program,
                            elapsed_ms = started.elapsed().as_millis(),
                            "best-effort async mux title command succeeded"
                        );
                    }
                    Err(err) => {
                        tracing::debug!(
                            program = %command.program,
                            elapsed_ms = started.elapsed().as_millis(),
                            error = %err,
                            "best-effort async mux title command failed"
                        );
                    }
                }
            }
        }
        MuxTitleAction::WriteOsc2(sequence) => {
            let started = Instant::now();
            match write_osc2_async(sequence.clone()).await {
                Ok(()) => {
                    tracing::debug!(
                        elapsed_ms = started.elapsed().as_millis(),
                        "best-effort async OSC 2 title write succeeded"
                    );
                }
                Err(err) => {
                    tracing::debug!(
                        elapsed_ms = started.elapsed().as_millis(),
                        error = %err,
                        "best-effort async OSC 2 title write failed"
                    );
                }
            }
        }
    }
}

/// Async best-effort multiplexer title sync using the process environment and explicit `options`.
pub async fn sync_mux_title_async(title: &str, options: MuxTitleOptions) {
    let env = MuxEnv::from_env();
    if let Some(action) = plan_mux_title_sync(title, &env, options) {
        apply_mux_title_action_async(&action, DEFAULT_MUX_COMMAND_TIMEOUT).await;
    }
}

/// Async best-effort multiplexer title sync using the process environment and effective
/// `launch` configuration (loaded off the Tokio worker thread, falling back to defaults).
pub async fn sync_mux_title_from_env_async(title: &str) {
    let options = tokio::task::spawn_blocking(|| {
        load_from_environment(None, &FlagOverrides::default())
            .map(|effective| MuxTitleOptions::from(&effective.config.launch))
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    sync_mux_title_async(title, options).await;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Debug, Default)]
    struct RecordingSink {
        commands: Vec<MuxCommand>,
        osc2_writes: Vec<String>,
        fail_commands: bool,
        fail_osc2: bool,
    }

    impl MuxTitleSink for RecordingSink {
        fn run_command(&mut self, command: &MuxCommand) -> Result<(), std::io::Error> {
            self.commands.push(command.clone());
            if self.fail_commands {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "binary missing",
                ))
            } else {
                Ok(())
            }
        }

        fn write_osc2(&mut self, sequence: &str) -> Result<(), std::io::Error> {
            self.osc2_writes.push(sequence.to_owned());
            if self.fail_osc2 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "no controlling tty",
                ))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn precedence_prefers_tmux_over_osc2() {
        let tmux_with_pane = MuxEnv {
            tmux: Some("/tmp/tmux-1000/default,123,0".to_owned()),
            tmux_pane: Some("%7".to_owned()),
        };
        assert_eq!(
            plan_mux_title_sync(
                "agentelegraph: ux",
                &tmux_with_pane,
                MuxTitleOptions::default()
            ),
            Some(MuxTitleAction::RunCommands(vec![MuxCommand {
                program: "tmux".to_owned(),
                args: vec![
                    "rename-window".to_owned(),
                    "-t".to_owned(),
                    "%7".to_owned(),
                    "--".to_owned(),
                    "agentelegraph: ux".to_owned(),
                ],
            }]))
        );

        let tmux_without_pane = MuxEnv {
            tmux: Some("/tmp/tmux-1000/default,123,0".to_owned()),
            ..MuxEnv::default()
        };
        assert_eq!(
            plan_mux_title_sync(
                "agentelegraph: ux",
                &tmux_without_pane,
                MuxTitleOptions::default()
            ),
            Some(MuxTitleAction::RunCommands(vec![MuxCommand {
                program: "tmux".to_owned(),
                args: vec![
                    "rename-window".to_owned(),
                    "--".to_owned(),
                    "agentelegraph: ux".to_owned(),
                ],
            }]))
        );

        let standalone = MuxEnv::default();
        assert_eq!(
            plan_mux_title_sync("agentelegraph: ux", &standalone, MuxTitleOptions::default()),
            Some(MuxTitleAction::WriteOsc2(
                "\x1b]2;agentelegraph: ux\x07".to_owned()
            ))
        );
    }

    #[test]
    fn sync_mux_title_false_is_a_noop_across_all_environments() {
        let disabled = MuxTitleOptions {
            sync_mux_title: false,
        };
        for env in [
            MuxEnv {
                tmux: Some("/tmp/tmux".to_owned()),
                tmux_pane: Some("%1".to_owned()),
            },
            MuxEnv::default(),
        ] {
            let mut sink = RecordingSink::default();
            sync_mux_title_with("my-session", &env, disabled, &mut sink);
            assert!(sink.commands.is_empty());
            assert!(sink.osc2_writes.is_empty());
        }
    }

    #[test]
    fn leading_dash_titles_are_separated_by_double_dash_for_tmux() {
        let title = "-t injected --flag";

        let tmux_pane_env = MuxEnv {
            tmux: Some("/tmp/tmux-1000/default,123,0".to_owned()),
            tmux_pane: Some("%42".to_owned()),
        };
        assert_eq!(
            plan_mux_title_sync(title, &tmux_pane_env, MuxTitleOptions::default()),
            Some(MuxTitleAction::RunCommands(vec![MuxCommand {
                program: "tmux".to_owned(),
                args: vec![
                    "rename-window".to_owned(),
                    "-t".to_owned(),
                    "%42".to_owned(),
                    "--".to_owned(),
                    title.to_owned(),
                ],
            }]))
        );
    }

    #[test]
    fn best_effort_execution_ignores_command_and_tty_errors_and_continues_remaining_commands() {
        let mut failing_cmd_sink = RecordingSink {
            fail_commands: true,
            ..RecordingSink::default()
        };
        let multi_cmd = MuxTitleAction::RunCommands(vec![
            MuxCommand {
                program: "tmux".to_owned(),
                args: vec![
                    "rename-window".to_owned(),
                    "--".to_owned(),
                    "peer-a".to_owned(),
                ],
            },
            MuxCommand {
                program: "tmux".to_owned(),
                args: vec![
                    "rename-window".to_owned(),
                    "--".to_owned(),
                    "peer-b".to_owned(),
                ],
            },
        ]);
        apply_mux_title_action(&multi_cmd, &mut failing_cmd_sink);
        assert_eq!(failing_cmd_sink.commands.len(), 2);

        let mut failing_osc_sink = RecordingSink {
            fail_osc2: true,
            ..RecordingSink::default()
        };
        sync_mux_title_with(
            "peer-a",
            &MuxEnv::default(),
            MuxTitleOptions::default(),
            &mut failing_osc_sink,
        );
        assert_eq!(failing_osc_sink.osc2_writes, vec!["\x1b]2;peer-a\x07"]);
    }

    #[test]
    fn blank_titles_and_control_characters_are_handled_safely() {
        let standalone = MuxEnv::default();
        assert_eq!(
            plan_mux_title_sync("   \t\n ", &standalone, MuxTitleOptions::default()),
            None
        );
        assert_eq!(
            format_osc2_sequence("bad\x1b]0;injected\x07title\n"),
            "\x1b]2;bad]0;injectedtitle\x07"
        );
    }

    #[test]
    fn mux_env_from_lookup_trims_and_ignores_blank_values() {
        let vars = BTreeMap::from([
            (ENV_TMUX, "   ".to_owned()),
            (ENV_TMUX_PANE, "  %12  ".to_owned()),
        ]);
        let env = MuxEnv::from_lookup(|key| vars.get(key).cloned());
        assert_eq!(
            env,
            MuxEnv {
                tmux: None,
                tmux_pane: Some("%12".to_owned()),
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_command_async_bounds_hanging_subprocesses_and_completes_fast_ones() {
        let fast = MuxCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "exit 0".to_owned()],
        };
        run_command_async(&fast, Duration::from_secs(2))
            .await
            .expect("fast async command should succeed");

        let failing = MuxCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "exit 7".to_owned()],
        };
        let fail_err = run_command_async(&failing, Duration::from_secs(2))
            .await
            .expect_err("non-zero async exit should fail");
        assert_eq!(fail_err.kind(), std::io::ErrorKind::Other);

        let hanging = MuxCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "sleep 5".to_owned()],
        };
        let started = Instant::now();
        let timeout_err = run_command_async(&hanging, Duration::from_millis(100))
            .await
            .expect_err("hanging async command must time out");
        let elapsed = started.elapsed();
        assert_eq!(timeout_err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            elapsed < Duration::from_secs(1),
            "expected bounded async timeout, took {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn system_mux_title_sink_bounds_hanging_subprocesses_and_completes_fast_ones() {
        let mut sink = SystemMuxTitleSink::with_timeout(Duration::from_secs(2));
        assert_eq!(sink.command_timeout(), Duration::from_secs(2));

        // Fast zero-exit command succeeds promptly.
        let fast = MuxCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "exit 0".to_owned()],
        };
        sink.run_command(&fast)
            .expect("fast command should succeed");

        // Non-zero exit surfaces an error.
        let failing = MuxCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "exit 7".to_owned()],
        };
        let fail_err = sink
            .run_command(&failing)
            .expect_err("non-zero exit should fail");
        assert_eq!(fail_err.kind(), std::io::ErrorKind::Other);

        // Hanging command is killed and reaped within the configured timeout.
        let mut bounded_sink = SystemMuxTitleSink::with_timeout(Duration::from_millis(100));
        assert_eq!(bounded_sink.command_timeout(), Duration::from_millis(100));
        let hanging = MuxCommand {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "sleep 5".to_owned()],
        };
        let started = Instant::now();
        let timeout_err = bounded_sink
            .run_command(&hanging)
            .expect_err("hanging command must time out");
        let elapsed = started.elapsed();
        assert_eq!(timeout_err.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            elapsed < Duration::from_secs(1),
            "expected bounded timeout, took {elapsed:?}"
        );
    }
}
