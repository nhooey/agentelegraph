//! Thin launcher (`agentelegraph launch`) that boots a user's existing AI CLI
//! from `PATH` directly into a pre-named, ready-to-receive `agentelegraph` session.

pub mod exit_banner;
#[cfg(unix)]
pub mod pty;

use std::path::Path;

pub use crate::core::{Harness, RegisterMode};
pub use exit_banner::{
    AGY_EXIT_BANNER, AGY_PROMPT_READY_MARKERS, ExitBannerWatcher, PromptReadyWatcher,
};
#[cfg(unix)]
pub use pty::{
    DEFAULT_MCP_READY_FALLBACK_TIMEOUT, ENV_MCP_READY_FALLBACK_MS, PtyCancelContext,
    PtyPromptInjection, cancel_agy_session_waiters, resolve_mcp_ready_fallback_timeout,
    run_pty_launch, should_use_pty_proxy, snapshot_mcp_tools_listed_count,
};

/// Environment variable carrying the structured registration mode from `agentelegraph launch`.
pub const ENV_LAUNCH_MODE: &str = "AGENTELEGRAPH_LAUNCH_MODE";
/// Environment variable carrying the resolved session name from `agentelegraph launch`
/// (set when an explicit `--name` or non-resume workspace default applies).
pub const ENV_LAUNCH_NAME: &str = "AGENTELEGRAPH_LAUNCH_NAME";

/// Concrete command line and environment overrides computed for launching a harness
/// (either from `PATH` or an explicit `--bin` path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl LaunchSpec {
    /// For `Harness::Antigravity` launches, removes the trailing
    /// `["--prompt-interactive", prompt]` pair and returns `(spec_without_prompt, prompt)`
    /// so the PTY proxy can inject `prompt` deterministically after MCP `tools/list`.
    #[must_use]
    pub fn take_agy_interactive_prompt(&self) -> Option<(Self, String)> {
        let len = self.args.len();
        if len >= 2 && self.args[len - 2] == "--prompt-interactive" {
            let prompt = self.args[len - 1].clone();
            let mut stripped = self.clone();
            stripped.args.truncate(len - 2);
            Some((stripped, prompt))
        } else {
            None
        }
    }
}

/// How the session name in a `launch` prompt was determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    /// Explicit `--name "<name>"` was passed.
    Explicit,
    /// No `--name` and not resuming: defaulted to `<cwd-basename>`.
    WorkspaceDefault,
    /// No `--name` and resuming (`--continue`/`--resume`/`-c`/`-r`): preserving existing title.
    ResumedTitle,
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

fn build_prompt(session_name: Option<&str>, name_source: NameSource, mode: RegisterMode) -> String {
    let mode_prefix = match mode {
        RegisterMode::Listen => "",
        RegisterMode::OnDemand => "on-demand; ",
        RegisterMode::SendOnly => "send-only; ",
    };
    match (session_name, name_source) {
        (Some(name), NameSource::WorkspaceDefault) => format!(
            "/agentelegraph register as {name:?} ({mode_prefix}defaulted from workspace directory; pass --name \"<name>\" at launch, or cancel, /rename, and re-run /agentelegraph register)"
        ),
        (Some(name), NameSource::Explicit) => format!(
            "/agentelegraph register as {name:?} ({mode_prefix}from --name; to change later, /rename and re-run /agentelegraph register)"
        ),
        (_, NameSource::ResumedTitle) | (None, _) => match mode {
            RegisterMode::Listen => "/agentelegraph register (preserving resumed session title; to change, /rename and re-run /agentelegraph register)".to_owned(),
            RegisterMode::OnDemand => "/agentelegraph register on-demand (preserving resumed session title; to change, /rename and re-run /agentelegraph register)".to_owned(),
            RegisterMode::SendOnly => "/agentelegraph register send-only (preserving resumed session title; to change, /rename and re-run /agentelegraph register)".to_owned(),
        },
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
    harness: Harness,
    explicit_name: Option<&str>,
    workspace: &Path,
    mode: RegisterMode,
    extra_args: &[String],
    bin_override: Option<&Path>,
) -> LaunchSpec {
    let trimmed_explicit = explicit_name.map(str::trim).filter(|s| !s.is_empty());
    let (session_name, name_source) = match trimmed_explicit {
        Some(name) => (Some(name.to_owned()), NameSource::Explicit),
        None if is_resuming_session(extra_args) => (None, NameSource::ResumedTitle),
        None => (
            Some(default_session_name(workspace)),
            NameSource::WorkspaceDefault,
        ),
    };
    let prompt = build_prompt(session_name.as_deref(), name_source, mode);
    let mut env = vec![(ENV_LAUNCH_MODE.to_owned(), mode.as_str().to_owned())];
    if let Some(ref name) = session_name {
        env.push((ENV_LAUNCH_NAME.to_owned(), name.clone()));
    }

    let args = match harness {
        Harness::Antigravity => extra_args
            .iter()
            .cloned()
            .chain(["--prompt-interactive".to_owned(), prompt])
            .collect(),
        Harness::ClaudeCode => session_name
            .into_iter()
            .flat_map(|name| ["--name".to_owned(), name])
            .chain(extra_args.iter().cloned())
            .chain(std::iter::once(prompt))
            .collect(),
        Harness::OpenCode => extra_args
            .iter()
            .cloned()
            .chain(["--prompt".to_owned(), prompt])
            .collect(),
        Harness::Codex => extra_args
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

    LaunchSpec { program, args, env }
}

/// Executes `spec` by replacing the current process on Unix (preserving TTY and wrappers)
/// or spawning and forwarding the exit code on non-Unix platforms.
pub fn exec_launch(spec: &LaunchSpec) -> Result<std::process::ExitCode, std::io::Error> {
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args);
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }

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
    fn builds_expected_commands_for_all_four_harnesses_in_listen_mode() {
        let ws = Path::new("/tmp/my-repo");
        let extra = vec!["--model".to_owned(), "fast".to_owned()];

        let agy = build_launch_spec(
            Harness::Antigravity,
            Some("my-agy"),
            ws,
            RegisterMode::Listen,
            &extra,
            None,
        );
        assert_eq!(agy.program, "agy");
        assert_eq!(
            agy.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "my-agy".to_owned()),
            ]
        );
        assert_eq!(
            agy.args,
            [
                "--model",
                "fast",
                "--prompt-interactive",
                "/agentelegraph register as \"my-agy\" (from --name; to change later, /rename and re-run /agentelegraph register)"
            ]
        );

        let (stripped, prompt) = agy.take_agy_interactive_prompt().unwrap();
        assert_eq!(stripped.args, ["--model", "fast"]);
        assert_eq!(
            prompt,
            "/agentelegraph register as \"my-agy\" (from --name; to change later, /rename and re-run /agentelegraph register)"
        );

        let claude = build_launch_spec(
            Harness::ClaudeCode,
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
                "/agentelegraph register as \"my-claude\" (from --name; to change later, /rename and re-run /agentelegraph register)"
            ]
        );
        assert!(claude.take_agy_interactive_prompt().is_none());

        let opencode =
            build_launch_spec(Harness::OpenCode, None, ws, RegisterMode::Listen, &[], None);
        assert_eq!(opencode.program, "opencode");
        assert_eq!(
            opencode.args,
            [
                "--prompt",
                "/agentelegraph register as \"my-repo\" (defaulted from workspace directory; pass --name \"<name>\" at launch, or cancel, /rename, and re-run /agentelegraph register)"
            ]
        );

        let codex = build_launch_spec(
            Harness::Codex,
            Some("my-codex"),
            ws,
            RegisterMode::Listen,
            &[],
            None,
        );
        assert_eq!(codex.program, "codex");
        assert_eq!(
            codex.args,
            [
                "/agentelegraph register as \"my-codex\" (from --name; to change later, /rename and re-run /agentelegraph register)"
            ]
        );
    }

    #[test]
    fn builds_on_demand_prompts_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        for harness in Harness::ALL {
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
                Some(
                    "/agentelegraph register as \"peer-a\" (on-demand; from --name; to change later, /rename and re-run /agentelegraph register)"
                )
            );

            let ws_default =
                build_launch_spec(harness, None, ws, RegisterMode::OnDemand, &[], None);
            assert_eq!(
                ws_default.args.last().map(String::as_str),
                Some(
                    "/agentelegraph register as \"my-repo\" (on-demand; defaulted from workspace directory; pass --name \"<name>\" at launch, or cancel, /rename, and re-run /agentelegraph register)"
                )
            );
        }
    }

    #[test]
    fn builds_send_only_prompts_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        for harness in Harness::ALL {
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
                Some(
                    "/agentelegraph register as \"sender-a\" (send-only; from --name; to change later, /rename and re-run /agentelegraph register)"
                )
            );

            let ws_default =
                build_launch_spec(harness, None, ws, RegisterMode::SendOnly, &[], None);
            assert_eq!(
                ws_default.args.last().map(String::as_str),
                Some(
                    "/agentelegraph register as \"my-repo\" (send-only; defaulted from workspace directory; pass --name \"<name>\" at launch, or cancel, /rename, and re-run /agentelegraph register)"
                )
            );
        }
    }

    #[test]
    fn resuming_without_explicit_name_preserves_native_title() {
        let ws = Path::new("/tmp/my-repo");
        for flag in ["--continue", "--resume", "-c", "-r", "--resume=abc123"] {
            let extra = vec![flag.to_owned()];

            let claude_listen = build_launch_spec(
                Harness::ClaudeCode,
                None,
                ws,
                RegisterMode::Listen,
                &extra,
                None,
            );
            assert_eq!(
                claude_listen.args,
                [
                    flag,
                    "/agentelegraph register (preserving resumed session title; to change, /rename and re-run /agentelegraph register)"
                ]
            );
            assert_eq!(
                claude_listen.env,
                vec![(ENV_LAUNCH_MODE.to_owned(), "listen".to_owned())]
            );

            let agy_on_demand = build_launch_spec(
                Harness::Antigravity,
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
                    "/agentelegraph register on-demand (preserving resumed session title; to change, /rename and re-run /agentelegraph register)"
                ]
            );

            let codex_send_only = build_launch_spec(
                Harness::Codex,
                None,
                ws,
                RegisterMode::SendOnly,
                &extra,
                None,
            );
            assert_eq!(
                codex_send_only.args,
                [
                    flag,
                    "/agentelegraph register send-only (preserving resumed session title; to change, /rename and re-run /agentelegraph register)"
                ]
            );
        }

        // Explicit --name still overrides when resuming.
        let extra = vec!["--continue".to_owned()];
        let claude_explicit = build_launch_spec(
            Harness::ClaudeCode,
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
                "/agentelegraph register as \"renamed-session\" (from --name; to change later, /rename and re-run /agentelegraph register)"
            ]
        );
        assert_eq!(
            claude_explicit.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "renamed-session".to_owned()),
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
            Harness::Antigravity,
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
                "/agentelegraph register as \"my-agy\" (from --name; to change later, /rename and re-run /agentelegraph register)"
            ]
        );

        let claude_bin = Path::new("/opt/wrappers/claude-env");
        let claude = build_launch_spec(
            Harness::ClaudeCode,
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
                "/agentelegraph register as \"my-claude\" (on-demand; from --name; to change later, /rename and re-run /agentelegraph register)"
            ]
        );

        let opencode_bin = Path::new("/opt/wrappers/opencode-env");
        let opencode = build_launch_spec(
            Harness::OpenCode,
            None,
            ws,
            RegisterMode::Listen,
            &[],
            Some(opencode_bin),
        );
        assert_eq!(opencode.program, "/opt/wrappers/opencode-env");
        assert_eq!(
            opencode.args,
            [
                "--prompt",
                "/agentelegraph register as \"my-repo\" (defaulted from workspace directory; pass --name \"<name>\" at launch, or cancel, /rename, and re-run /agentelegraph register)"
            ]
        );

        // Resume flags still omit the forced session name when --bin is set.
        for flag in ["--continue", "--resume", "-c", "-r"] {
            let resumed = build_launch_spec(
                Harness::Antigravity,
                None,
                ws,
                RegisterMode::Listen,
                &[flag.to_owned()],
                Some(agy_bin),
            );
            assert_eq!(resumed.program, agy_bin.to_string_lossy());
            assert_eq!(
                resumed.args,
                [
                    flag,
                    "--prompt-interactive",
                    "/agentelegraph register (preserving resumed session title; to change, /rename and re-run /agentelegraph register)"
                ]
            );
        }

        // Empty --bin falls back to the harness's bare binary name.
        let empty_override = build_launch_spec(
            Harness::Codex,
            Some("my-codex"),
            ws,
            RegisterMode::Listen,
            &[],
            Some(Path::new("")),
        );
        assert_eq!(empty_override.program, "codex");
    }
}
