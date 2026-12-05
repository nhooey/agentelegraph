//! Thin launcher (`agentelegraph launch`) that boots a user's existing AI CLI
//! from `PATH` directly into a pre-named, ready-to-receive `agentelegraph` session.

use std::path::Path;

use clap::ValueEnum;

/// Supported AI CLI harnesses for `agentelegraph launch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LaunchHarness {
    Agy,
    Claude,
    Codex,
    Opencode,
}

impl LaunchHarness {
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }

    pub const fn vendor_label(self) -> &'static str {
        match self {
            Self::Agy => "antigravity",
            Self::Claude => "claude-code",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
        }
    }
}

/// Concrete command line computed for launching a harness from `PATH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// Derives a fallback session name from the workspace directory basename.
pub fn default_session_name(workspace: &Path, harness: LaunchHarness) -> String {
    let base = workspace
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("session");
    format!("{base}-{}", harness.binary_name())
}

/// Builds the exact program and argument vector to launch `harness` in listening mode.
pub fn build_launch_spec(
    harness: LaunchHarness,
    session_name: &str,
    workspace: &Path,
    extra_args: &[String],
) -> LaunchSpec {
    let ws = workspace.display().to_string();
    let vendor = harness.vendor_label();

    let args = match harness {
        LaunchHarness::Agy => {
            let prompt = format!(
                "Join agentelegraph in non-blocking listening mode:\n\
                 1. Ensure this conversation is named {session_name:?} and call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}.\n\
                 2. Park a single `wait_for_message` call with timeout_seconds=-1 in the background so you wake reactively on inbound messages.\n\
                 3. Whenever an inbound message arrives, act on it and immediately re-park `wait_for_message(timeout_seconds: -1)` at the end of the turn."
            );
            extra_args
                .iter()
                .cloned()
                .chain(["--prompt-interactive".to_owned(), prompt])
                .collect()
        }
        LaunchHarness::Claude => {
            let prompt = format!(
                "Call `register` on agentelegraph with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}, and confirm this session is ready to receive MCP Channel messages."
            );
            ["--name".to_owned(), session_name.to_owned()]
                .into_iter()
                .chain(extra_args.iter().cloned())
                .chain(std::iter::once(prompt))
                .collect()
        }
        LaunchHarness::Opencode => {
            let prompt = format!(
                "Call `register` on agentelegraph with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}, and report ready for peer messages."
            );
            extra_args
                .iter()
                .cloned()
                .chain(["--prompt".to_owned(), prompt])
                .collect()
        }
        LaunchHarness::Codex => {
            let prompt = format!(
                "Call `register` on agentelegraph with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}, then call `wait_for_message` when waiting for peer messages."
            );
            extra_args
                .iter()
                .cloned()
                .chain(std::iter::once(prompt))
                .collect()
        }
    };

    LaunchSpec {
        program: harness.binary_name().to_owned(),
        args,
    }
}

/// Executes `spec` by replacing the current process on Unix (preserving TTY and wrappers)
/// or spawning and forwarding the exit code on non-Unix platforms.
pub fn exec_launch(spec: &LaunchSpec) -> Result<std::process::ExitCode, std::io::Error> {
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args);

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cmd.exec())
    }

    #[cfg(not(unix))]
    {
        let status = cmd.status()?;
        Ok(if status.success() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::FAILURE
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_commands_for_all_four_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        let extra = vec!["--model".to_owned(), "fast".to_owned()];

        let agy = build_launch_spec(LaunchHarness::Agy, "my-agy", ws, &extra);
        assert_eq!(agy.program, "agy");
        assert_eq!(&agy.args[..2], ["--model", "fast"]);
        assert_eq!(agy.args[2], "--prompt-interactive");
        assert!(agy.args[3].contains("timeout_seconds=-1"));
        assert!(agy.args[3].contains("re-park"));

        let claude = build_launch_spec(LaunchHarness::Claude, "my-claude", ws, &extra);
        assert_eq!(claude.program, "claude");
        assert_eq!(&claude.args[..2], ["--name", "my-claude"]);
        assert_eq!(&claude.args[2..4], ["--model", "fast"]);

        let opencode = build_launch_spec(LaunchHarness::Opencode, "my-oc", ws, &[]);
        assert_eq!(opencode.program, "opencode");
        assert_eq!(opencode.args[0], "--prompt");

        let codex = build_launch_spec(LaunchHarness::Codex, "my-codex", ws, &[]);
        assert_eq!(codex.program, "codex");
        assert!(codex.args[0].contains("my-codex"));
    }

    #[test]
    fn default_session_name_uses_workspace_basename() {
        assert_eq!(
            default_session_name(Path::new("/repos/agentelegraph"), LaunchHarness::Agy),
            "agentelegraph-agy"
        );
    }
}
