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

/// Registration mode controlling how a launched session handles inbound messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum RegisterMode {
    /// Register and stay continuously ready for inbound messages via the harness's best non-blocking mechanism.
    #[default]
    Listen,
    /// Register so peers can discover and message you; check messages explicitly when ready.
    OnDemand,
    /// Register to send messages without calling `wait_for_message`.
    SendOnly,
}

impl RegisterMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listen => "listen",
            Self::OnDemand => "on-demand",
            Self::SendOnly => "send-only",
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

fn build_prompt(
    harness: LaunchHarness,
    session_name: &str,
    workspace: &Path,
    mode: RegisterMode,
) -> String {
    let ws = workspace.display().to_string();
    let vendor = harness.vendor_label();
    let mode_name = mode.as_str();

    match (harness, mode) {
        (LaunchHarness::Agy, RegisterMode::Listen) => format!(
            "Join agentelegraph in {mode_name} mode:\n\
             1. Ensure this conversation is named {session_name:?} and call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}.\n\
             2. Park a single `wait_for_message` call with timeout_seconds=-1 in the background so you wake reactively on inbound messages.\n\
             3. Whenever an inbound message arrives, act on it and immediately re-park `wait_for_message(timeout_seconds: -1)` at the end of the turn."
        ),
        (LaunchHarness::Agy, RegisterMode::OnDemand) => format!(
            "Join agentelegraph in {mode_name} mode:\n\
             1. Ensure this conversation is named {session_name:?} and call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}.\n\
             2. Do not park a continuous background listener; check messages explicitly with `wait_for_message(timeout_seconds: 0)` (or a short timeout) when ready."
        ),
        (LaunchHarness::Agy, RegisterMode::SendOnly) => format!(
            "Join agentelegraph in {mode_name} mode:\n\
             1. Ensure this conversation is named {session_name:?} and call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}.\n\
             2. Send peer messages with `send_message` as needed and do not call `wait_for_message`."
        ),
        (LaunchHarness::Claude, RegisterMode::Listen) => format!(
            "Join agentelegraph in {mode_name} mode: call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}, and confirm this session is ready to receive MCP Channel messages (draining missed messages with `wait_for_message` after reconnects)."
        ),
        (LaunchHarness::Opencode, RegisterMode::Listen) => format!(
            "Join agentelegraph in {mode_name} mode: call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}, and stay ready for inbound peer messages via the plugin listener or a bounded `wait_for_message`."
        ),
        (LaunchHarness::Codex, RegisterMode::Listen) => format!(
            "Join agentelegraph in {mode_name} mode: call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}, then call `wait_for_message` with a bounded timeout when waiting for peer messages."
        ),
        (
            LaunchHarness::Claude | LaunchHarness::Opencode | LaunchHarness::Codex,
            RegisterMode::OnDemand,
        ) => format!(
            "Join agentelegraph in {mode_name} mode: call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}, without parking a continuous listener; check messages explicitly with `wait_for_message(timeout_seconds: 0)` (or a short timeout) when ready."
        ),
        (
            LaunchHarness::Claude | LaunchHarness::Opencode | LaunchHarness::Codex,
            RegisterMode::SendOnly,
        ) => format!(
            "Join agentelegraph in {mode_name} mode: call `register` with session_id={session_name:?}, vendor={vendor:?}, workspace={ws:?}; send peer messages with `send_message` as needed and do not call `wait_for_message`."
        ),
    }
}

/// Builds the exact program and argument vector to launch `harness` in the requested mode.
pub fn build_launch_spec(
    harness: LaunchHarness,
    session_name: &str,
    workspace: &Path,
    mode: RegisterMode,
    extra_args: &[String],
) -> LaunchSpec {
    let prompt = build_prompt(harness, session_name, workspace, mode);

    let args = match harness {
        LaunchHarness::Agy => extra_args
            .iter()
            .cloned()
            .chain(["--prompt-interactive".to_owned(), prompt])
            .collect(),
        LaunchHarness::Claude => ["--name".to_owned(), session_name.to_owned()]
            .into_iter()
            .chain(extra_args.iter().cloned())
            .chain(std::iter::once(prompt))
            .collect(),
        LaunchHarness::Opencode => extra_args
            .iter()
            .cloned()
            .chain(["--prompt".to_owned(), prompt])
            .collect(),
        LaunchHarness::Codex => extra_args
            .iter()
            .cloned()
            .chain(std::iter::once(prompt))
            .collect(),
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

    const ALL_HARNESSES: [LaunchHarness; 4] = [
        LaunchHarness::Agy,
        LaunchHarness::Claude,
        LaunchHarness::Opencode,
        LaunchHarness::Codex,
    ];

    #[test]
    fn register_mode_defaults_to_listen_and_formats_kebab_case() {
        assert_eq!(RegisterMode::default(), RegisterMode::Listen);
        assert_eq!(RegisterMode::Listen.as_str(), "listen");
        assert_eq!(RegisterMode::OnDemand.as_str(), "on-demand");
        assert_eq!(RegisterMode::SendOnly.as_str(), "send-only");
    }

    #[test]
    fn builds_expected_commands_for_all_four_harnesses_in_listen_mode() {
        let ws = Path::new("/tmp/my-repo");
        let extra = vec!["--model".to_owned(), "fast".to_owned()];

        let agy = build_launch_spec(
            LaunchHarness::Agy,
            "my-agy",
            ws,
            RegisterMode::Listen,
            &extra,
        );
        assert_eq!(agy.program, "agy");
        assert_eq!(&agy.args[..2], ["--model", "fast"]);
        assert_eq!(agy.args[2], "--prompt-interactive");
        assert!(agy.args[3].contains("listen mode"));
        assert!(agy.args[3].contains("timeout_seconds=-1"));
        assert!(agy.args[3].contains("re-park"));

        let claude = build_launch_spec(
            LaunchHarness::Claude,
            "my-claude",
            ws,
            RegisterMode::Listen,
            &extra,
        );
        assert_eq!(claude.program, "claude");
        assert_eq!(&claude.args[..2], ["--name", "my-claude"]);
        assert_eq!(&claude.args[2..4], ["--model", "fast"]);
        assert!(claude.args[4].contains("listen mode"));
        assert!(claude.args[4].contains("MCP Channel"));

        let opencode = build_launch_spec(
            LaunchHarness::Opencode,
            "my-oc",
            ws,
            RegisterMode::Listen,
            &[],
        );
        assert_eq!(opencode.program, "opencode");
        assert_eq!(opencode.args[0], "--prompt");
        assert!(opencode.args[1].contains("listen mode"));
        assert!(opencode.args[1].contains("plugin listener"));

        let codex = build_launch_spec(
            LaunchHarness::Codex,
            "my-codex",
            ws,
            RegisterMode::Listen,
            &[],
        );
        assert_eq!(codex.program, "codex");
        assert!(codex.args[0].contains("my-codex"));
        assert!(codex.args[0].contains("listen mode"));
        assert!(codex.args[0].contains("bounded timeout"));
    }

    #[test]
    fn builds_on_demand_prompts_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        for harness in ALL_HARNESSES {
            let spec = build_launch_spec(harness, "peer-a", ws, RegisterMode::OnDemand, &[]);
            let prompt = spec.args.last().unwrap();
            assert!(prompt.contains("on-demand mode"));
            assert!(prompt.contains("peer-a"));
            assert!(prompt.contains("wait_for_message(timeout_seconds: 0)"));
            assert!(!prompt.contains("timeout_seconds=-1"));
            assert!(!prompt.contains("re-park"));
        }
    }

    #[test]
    fn builds_send_only_prompts_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        for harness in ALL_HARNESSES {
            let spec = build_launch_spec(harness, "sender-a", ws, RegisterMode::SendOnly, &[]);
            let prompt = spec.args.last().unwrap();
            assert!(prompt.contains("send-only mode"));
            assert!(prompt.contains("sender-a"));
            assert!(prompt.contains("send_message"));
            assert!(prompt.contains("do not call `wait_for_message`"));
            assert!(!prompt.contains("timeout_seconds=-1"));
        }
    }

    #[test]
    fn default_session_name_uses_workspace_basename() {
        assert_eq!(
            default_session_name(Path::new("/repos/agentelegraph"), LaunchHarness::Agy),
            "agentelegraph-agy"
        );
    }
}
