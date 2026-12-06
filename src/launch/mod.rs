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

/// Concrete command line computed for launching a harness (either from `PATH` or an explicit `--bin` path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// Derives a fallback session name from the workspace directory basename.
pub fn default_session_name(workspace: &Path) -> String {
    workspace
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("session")
        .to_owned()
}

/// Returns true when `extra_args` includes a resume/continue flag (`--continue`, `--resume`, `-c`, `-r`).
pub fn is_resuming_session(extra_args: &[String]) -> bool {
    extra_args.iter().any(|arg| {
        matches!(arg.as_str(), "--continue" | "--resume" | "-c" | "-r")
            || arg.starts_with("--resume=")
            || arg.starts_with("--continue=")
    })
}

fn build_prompt(session_name: Option<&str>, mode: RegisterMode) -> String {
    match (session_name, mode) {
        (None, RegisterMode::Listen) => "/agentelegraph register".to_owned(),
        (None, RegisterMode::OnDemand) => "/agentelegraph register on-demand".to_owned(),
        (None, RegisterMode::SendOnly) => "/agentelegraph register send-only".to_owned(),
        (Some(name), RegisterMode::Listen) => format!("/agentelegraph register as {name:?}"),
        (Some(name), RegisterMode::OnDemand) => {
            format!("/agentelegraph register as {name:?} (on-demand)")
        }
        (Some(name), RegisterMode::SendOnly) => {
            format!("/agentelegraph register as {name:?} (send-only)")
        }
    }
}

/// Builds the exact program and argument vector to launch `harness` in the requested mode.
///
/// When `explicit_name` is `None` and `extra_args` resumes an existing conversation
/// (`--continue`, `--resume`, `-c`, or `-r`), no session name is forced so the resumed
/// session keeps its existing native title.
///
/// When `bin_override` is `Some` and non-empty, `LaunchSpec.program` uses that exact path
/// instead of resolving `harness.binary_name()` from `PATH`, preventing wrapper recursion.
pub fn build_launch_spec(
    harness: LaunchHarness,
    explicit_name: Option<&str>,
    workspace: &Path,
    mode: RegisterMode,
    extra_args: &[String],
    bin_override: Option<&Path>,
) -> LaunchSpec {
    let trimmed_explicit = explicit_name.map(str::trim).filter(|s| !s.is_empty());
    let session_name = match trimmed_explicit {
        Some(name) => Some(name.to_owned()),
        None if is_resuming_session(extra_args) => None,
        None => Some(default_session_name(workspace)),
    };
    let prompt = build_prompt(session_name.as_deref(), mode);

    let args = match harness {
        LaunchHarness::Agy => extra_args
            .iter()
            .cloned()
            .chain(["--prompt-interactive".to_owned(), prompt])
            .collect(),
        LaunchHarness::Claude => session_name
            .into_iter()
            .flat_map(|name| ["--name".to_owned(), name])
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

    let program = bin_override
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(
            || harness.binary_name().to_owned(),
            |path| path.to_string_lossy().into_owned(),
        );

    LaunchSpec { program, args }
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
            Some("my-agy"),
            ws,
            RegisterMode::Listen,
            &extra,
            None,
        );
        assert_eq!(agy.program, "agy");
        assert_eq!(
            agy.args,
            [
                "--model",
                "fast",
                "--prompt-interactive",
                "/agentelegraph register as \"my-agy\""
            ]
        );

        let claude = build_launch_spec(
            LaunchHarness::Claude,
            Some("my-claude"),
            ws,
            RegisterMode::Listen,
            &extra,
            None,
        );
        assert_eq!(claude.program, "claude");
        assert_eq!(
            claude.args,
            [
                "--name",
                "my-claude",
                "--model",
                "fast",
                "/agentelegraph register as \"my-claude\""
            ]
        );

        let opencode = build_launch_spec(
            LaunchHarness::Opencode,
            None,
            ws,
            RegisterMode::Listen,
            &[],
            None,
        );
        assert_eq!(opencode.program, "opencode");
        assert_eq!(
            opencode.args,
            ["--prompt", "/agentelegraph register as \"my-repo\""]
        );

        let codex = build_launch_spec(
            LaunchHarness::Codex,
            Some("my-codex"),
            ws,
            RegisterMode::Listen,
            &[],
            None,
        );
        assert_eq!(codex.program, "codex");
        assert_eq!(codex.args, ["/agentelegraph register as \"my-codex\""]);
    }

    #[test]
    fn builds_on_demand_prompts_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        for harness in ALL_HARNESSES {
            let spec = build_launch_spec(
                harness,
                Some("peer-a"),
                ws,
                RegisterMode::OnDemand,
                &[],
                None,
            );
            assert_eq!(
                spec.args.last().map(String::as_str),
                Some("/agentelegraph register as \"peer-a\" (on-demand)")
            );
        }
    }

    #[test]
    fn builds_send_only_prompts_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        for harness in ALL_HARNESSES {
            let spec = build_launch_spec(
                harness,
                Some("sender-a"),
                ws,
                RegisterMode::SendOnly,
                &[],
                None,
            );
            assert_eq!(
                spec.args.last().map(String::as_str),
                Some("/agentelegraph register as \"sender-a\" (send-only)")
            );
        }
    }

    #[test]
    fn resuming_without_explicit_name_preserves_native_title() {
        let ws = Path::new("/tmp/my-repo");
        for flag in ["--continue", "--resume", "-c", "-r", "--resume=abc123"] {
            let extra = vec![flag.to_owned()];

            let claude_listen = build_launch_spec(
                LaunchHarness::Claude,
                None,
                ws,
                RegisterMode::Listen,
                &extra,
                None,
            );
            assert_eq!(claude_listen.args, [flag, "/agentelegraph register"]);

            let agy_on_demand = build_launch_spec(
                LaunchHarness::Agy,
                None,
                ws,
                RegisterMode::OnDemand,
                &extra,
                None,
            );
            assert_eq!(
                agy_on_demand.args,
                [
                    flag,
                    "--prompt-interactive",
                    "/agentelegraph register on-demand"
                ]
            );

            let codex_send_only = build_launch_spec(
                LaunchHarness::Codex,
                None,
                ws,
                RegisterMode::SendOnly,
                &extra,
                None,
            );
            assert_eq!(
                codex_send_only.args,
                [flag, "/agentelegraph register send-only"]
            );
        }

        // Explicit --name still overrides when resuming.
        let extra = vec!["--continue".to_owned()];
        let claude_explicit = build_launch_spec(
            LaunchHarness::Claude,
            Some("renamed-session"),
            ws,
            RegisterMode::Listen,
            &extra,
            None,
        );
        assert_eq!(
            claude_explicit.args,
            [
                "--name",
                "renamed-session",
                "--continue",
                "/agentelegraph register as \"renamed-session\""
            ]
        );
    }

    #[test]
    fn default_session_name_uses_workspace_basename_without_harness_suffix() {
        assert_eq!(
            default_session_name(Path::new("/repos/agentelegraph")),
            "agentelegraph"
        );
        assert_eq!(default_session_name(Path::new("/")), "session");
    }

    #[test]
    fn bin_override_replaces_program_while_preserving_harness_flags_and_resume_behavior() {
        let ws = Path::new("/tmp/my-repo");
        let agy_bin = Path::new("/nix/store/00000000000000000000000000000000-agy-env/bin/agy-env");
        let agy = build_launch_spec(
            LaunchHarness::Agy,
            Some("my-agy"),
            ws,
            RegisterMode::Listen,
            &["--model".to_owned(), "fast".to_owned()],
            Some(agy_bin),
        );
        assert_eq!(
            agy.program,
            "/nix/store/00000000000000000000000000000000-agy-env/bin/agy-env"
        );
        assert_eq!(
            agy.args,
            [
                "--model",
                "fast",
                "--prompt-interactive",
                "/agentelegraph register as \"my-agy\""
            ]
        );

        let claude_bin = Path::new("/opt/wrappers/claude-env");
        let claude = build_launch_spec(
            LaunchHarness::Claude,
            Some("my-claude"),
            ws,
            RegisterMode::OnDemand,
            &["--verbose".to_owned()],
            Some(claude_bin),
        );
        assert_eq!(claude.program, "/opt/wrappers/claude-env");
        assert_eq!(
            claude.args,
            [
                "--name",
                "my-claude",
                "--verbose",
                "/agentelegraph register as \"my-claude\" (on-demand)"
            ]
        );

        let opencode_bin = Path::new("/opt/wrappers/opencode-env");
        let opencode = build_launch_spec(
            LaunchHarness::Opencode,
            None,
            ws,
            RegisterMode::Listen,
            &[],
            Some(opencode_bin),
        );
        assert_eq!(opencode.program, "/opt/wrappers/opencode-env");
        assert_eq!(
            opencode.args,
            ["--prompt", "/agentelegraph register as \"my-repo\""]
        );

        // Resume flags still omit the forced session name when --bin is set.
        for flag in ["--continue", "--resume", "-c", "-r"] {
            let resumed = build_launch_spec(
                LaunchHarness::Agy,
                None,
                ws,
                RegisterMode::Listen,
                &[flag.to_owned()],
                Some(agy_bin),
            );
            assert_eq!(resumed.program, agy_bin.to_string_lossy());
            assert_eq!(
                resumed.args,
                [flag, "--prompt-interactive", "/agentelegraph register"]
            );
        }

        // Empty --bin falls back to the harness's bare binary name.
        let empty_override = build_launch_spec(
            LaunchHarness::Codex,
            Some("my-codex"),
            ws,
            RegisterMode::Listen,
            &[],
            Some(Path::new("")),
        );
        assert_eq!(empty_override.program, "codex");
    }
}
