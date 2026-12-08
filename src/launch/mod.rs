//! Thin launcher (`agentelegraph launch`) that boots a user's existing AI CLI
//! from `PATH` directly into a pre-named, ready-to-receive `agentelegraph` session.

pub mod exit_banner;
pub mod mux_title;
pub mod prompt;
#[cfg(unix)]
pub mod pty;

use std::path::Path;

pub use crate::core::{Harness, RegisterMode};
pub use exit_banner::{
    AGY_EXIT_BANNER, AGY_PROMPT_READY_MARKERS, AnyNeedle, ExitBannerWatcher, PromptReadyWatcher,
    SingleNeedle, StreamMatcher, StreamPredicate,
};
pub use mux_title::{
    ENV_CMUX_SURFACE_ID, ENV_TMUX, MuxCommand, MuxEnv, MuxTitleAction, MuxTitleOptions,
    MuxTitleSink, SystemMuxTitleSink, apply_mux_title_action, format_osc2_sequence,
    plan_mux_title_sync, sync_mux_title, sync_mux_title_from_env, sync_mux_title_with,
};
pub use prompt::{
    PromptDecision, PromptEligibilityInput, TtyPromptOutcome, expand_name_shorthand,
    format_collision_notice, format_prompted_session_name, has_session_collision, is_tty_available,
    next_available_session_name, prompt_session_name_on_tty, prompt_session_name_with_io,
    should_prompt_for_name, should_query_broker_for_prompt,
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
/// (set when an explicit `--session-title`/`--name` or non-resume workspace default applies).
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
    /// Explicit `--session-title "<name>"` / `--name "<name>"` (or Claude's native `--name`) was passed.
    Explicit,
    /// No explicit session title and not resuming: defaulted to `<cwd-basename>`.
    WorkspaceDefault,
    /// No explicit session title and resuming (`--continue`/`--resume`/`-c`/`-r`): preserving existing title.
    ResumedTitle,
}

/// Resolved session name and provenance computed before assembling a [`LaunchSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedName {
    pub session_name: Option<String>,
    pub name_source: NameSource,
}

/// Parsed and normalized launch inputs produced before finalizing the session name
/// and assembling a concrete [`LaunchSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchInputs {
    pub harness: Harness,
    pub filtered_extra_args: Vec<String>,
    pub is_resuming: bool,
    pub initial_name: ResolvedName,
}

fn trim_non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Intercepts universal `--session-title` (and, for Claude Code, native `--name`)
/// flags from `extra_args` before they are forwarded to the child harness CLI.
///
/// Recognized forms:
/// - `--session-title <value>` and `--session-title=<value>` for all harnesses
/// - `--name <value>` and `--name=<value>` for `Harness::ClaudeCode` only
///
/// Scanning stops at a literal `--` separator so positional arguments after `--`
/// are forwarded verbatim. When multiple naming flags appear in `extra_args`,
/// the last non-empty value wins. Stripped flags are omitted from the returned
/// argument vector so child CLIs never receive an unknown `--session-title` flag
/// or duplicate `--name` flags.
#[must_use]
pub fn extract_session_title_from_extra_args(
    harness: Harness,
    extra_args: &[String],
) -> (Option<String>, Vec<String>) {
    let flags: &[&str] = if harness == Harness::ClaudeCode {
        &["--session-title", "--name"]
    } else {
        &["--session-title"]
    };
    let mut extracted: Option<String> = None;
    let mut filtered = Vec::with_capacity(extra_args.len());
    let mut iter = extra_args.iter();

    while let Some(arg) = iter.next() {
        if arg == "--" {
            filtered.push(arg.clone());
            filtered.extend(iter.cloned());
            break;
        }
        if let Some(value) = flags.iter().find_map(|flag| {
            if arg == flag {
                Some(iter.next().map(String::as_str))
            } else {
                arg.strip_prefix(flag)
                    .and_then(|rest| rest.strip_prefix('='))
                    .map(Some)
            }
        }) {
            if let Some(trimmed) = value.and_then(trim_non_empty) {
                extracted = Some(trimmed.to_owned());
            }
            continue;
        }
        filtered.push(arg.clone());
    }

    (extracted, filtered)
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

/// Markdown blockquote prefix so dynamically wrapped hint lines stay indented in `agy`.
const PROMPT_HINT_PREFIX: &str = "> ";
const REGISTER_CMD: &str = "/agentelegraph register";
const RENAME_AND_RERUN: &str = "/rename and re-run /agentelegraph register";

fn build_prompt(session_name: Option<&str>, name_source: NameSource, mode: RegisterMode) -> String {
    let mode_prefix = match mode {
        RegisterMode::Listen => "",
        RegisterMode::OnDemand => "on-demand; ",
        RegisterMode::SendOnly => "send-only; ",
    };
    let (cmd, hint) = match (session_name, name_source) {
        (Some(name), NameSource::WorkspaceDefault) => (
            format!("{REGISTER_CMD} as {name:?}"),
            format!(
                "{mode_prefix}defaulted from workspace directory; pass --session-title \"<name>\" at launch, or cancel, /rename, and re-run {REGISTER_CMD}"
            ),
        ),
        (Some(name), NameSource::Explicit) => (
            format!("{REGISTER_CMD} as {name:?}"),
            format!("{mode_prefix}from --session-title; to change later, {RENAME_AND_RERUN}"),
        ),
        (Some(_) | None, NameSource::ResumedTitle)
        | (None, NameSource::WorkspaceDefault | NameSource::Explicit) => {
            let cmd = match mode {
                RegisterMode::Listen => REGISTER_CMD.to_owned(),
                RegisterMode::OnDemand => format!("{REGISTER_CMD} on-demand"),
                RegisterMode::SendOnly => format!("{REGISTER_CMD} send-only"),
            };
            (
                cmd,
                format!("preserving resumed session title; to change, {RENAME_AND_RERUN}"),
            )
        }
    };
    format!("{cmd}\n{PROMPT_HINT_PREFIX}({hint})")
}

/// Returns true when `extra_args` already carries a prompt flag for `harness`
/// so re-entrant wrapper launches do not append a duplicate prompt.
///
/// Scanning stops at a literal `--` separator.
#[must_use]
pub fn has_existing_prompt_arg(harness: Harness, extra_args: &[String]) -> bool {
    for arg in extra_args {
        if arg == "--" {
            break;
        }
        match harness {
            Harness::Antigravity => {
                if matches!(arg.as_str(), "--prompt-interactive" | "-i")
                    || arg.starts_with("--prompt-interactive=")
                {
                    return true;
                }
            }
            Harness::OpenCode => {
                if arg == "--prompt" || arg.starts_with("--prompt=") {
                    return true;
                }
            }
            Harness::ClaudeCode | Harness::Codex => {}
        }
    }
    false
}

/// Builds the exact program and argument vector to launch `harness` in the requested mode.
///
/// Session title precedence:
/// 1. Explicit `explicit_name` (`--session-title` / `--name` passed before `--`)
/// 2. `--session-title` (all harnesses) or native `--name` (Claude Code only) intercepted
///    from `extra_args` (last non-empty wins; stripped from forwarded args)
/// 3. When neither is given and `extra_args` resumes an existing conversation
///    (`--continue`, `--resume`, `-c`, or `-r`), no session name is forced so the resumed
///    session keeps its existing native title
/// 4. Otherwise, defaults to the workspace directory basename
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
    build_launch_spec_with_inherited(
        harness,
        explicit_name,
        None,
        workspace,
        mode,
        extra_args,
        bin_override,
    )
}

/// Resolves launch inputs (filtered arguments, resume detection, and initial session name)
/// before assembling a concrete [`LaunchSpec`].
///
/// Session title precedence:
/// 1. Explicit `explicit_name` (`--session-title` / `--name` passed before `--`)
/// 2. `--session-title` (all harnesses) or native `--name` (Claude Code only) intercepted
///    from `extra_args` (last non-empty wins; stripped from forwarded args)
/// 3. Inherited `inherited_name` (e.g. `AGENTELEGRAPH_LAUNCH_NAME` on wrapper re-entry)
/// 4. When none of the above are given and `extra_args` resumes an existing conversation
///    (`--continue`, `--resume`, `-c`, or `-r`), no session name is forced so the resumed
///    session keeps its existing native title
/// 5. Otherwise, defaults to the workspace directory basename
#[must_use]
pub fn resolve_launch_inputs(
    harness: Harness,
    explicit_name: Option<&str>,
    inherited_name: Option<&str>,
    workspace: &Path,
    extra_args: &[String],
) -> LaunchInputs {
    let (extracted_title, filtered_extra_args) =
        extract_session_title_from_extra_args(harness, extra_args);
    let is_resuming = is_resuming_session(&filtered_extra_args);
    let trimmed_explicit = explicit_name
        .and_then(trim_non_empty)
        .or(extracted_title.as_deref())
        .or_else(|| inherited_name.and_then(trim_non_empty));
    let initial_name = match trimmed_explicit {
        Some(name) => ResolvedName {
            session_name: Some(name.to_owned()),
            name_source: NameSource::Explicit,
        },
        None if is_resuming => ResolvedName {
            session_name: None,
            name_source: NameSource::ResumedTitle,
        },
        None => ResolvedName {
            session_name: Some(default_session_name(workspace)),
            name_source: NameSource::WorkspaceDefault,
        },
    };

    LaunchInputs {
        harness,
        filtered_extra_args,
        is_resuming,
        initial_name,
    }
}

/// Assembles a concrete [`LaunchSpec`] from previously resolved [`LaunchInputs`] and a
/// finalized [`ResolvedName`].
///
/// Separating input resolution from spec assembly allows callers (such as collision checks
/// or interactive prompts) to inspect or override `initial_name` before constructing harness
/// arguments, environment variables, and startup prompts.
///
/// For `Harness::Antigravity` (`--prompt-interactive` / `-i`) and `Harness::OpenCode`
/// (`--prompt`), if `inputs.filtered_extra_args` already carries a prompt flag, no duplicate
/// prompt flag is appended.
///
/// When `bin_override` is `Some` and non-empty, `LaunchSpec.program` uses that exact path
/// instead of resolving `inputs.harness.binary_name()` from `PATH`, preventing wrapper recursion.
#[must_use]
pub fn build_launch_spec_from_inputs(
    inputs: LaunchInputs,
    final_name: ResolvedName,
    mode: RegisterMode,
    bin_override: Option<&Path>,
) -> LaunchSpec {
    let prompt = build_prompt(
        final_name.session_name.as_deref(),
        final_name.name_source,
        mode,
    );
    let env = std::iter::once((ENV_LAUNCH_MODE.to_owned(), mode.as_str().to_owned()))
        .chain(
            final_name
                .session_name
                .as_ref()
                .map(|name| (ENV_LAUNCH_NAME.to_owned(), name.clone())),
        )
        .collect();

    let has_prompt = has_existing_prompt_arg(inputs.harness, &inputs.filtered_extra_args);
    let args = match inputs.harness {
        Harness::Antigravity => {
            if has_prompt {
                inputs.filtered_extra_args
            } else {
                inputs
                    .filtered_extra_args
                    .into_iter()
                    .chain(["--prompt-interactive".to_owned(), prompt])
                    .collect()
            }
        }
        Harness::ClaudeCode => final_name
            .session_name
            .into_iter()
            .flat_map(|name| ["--name".to_owned(), name])
            .chain(inputs.filtered_extra_args)
            .chain(std::iter::once(prompt))
            .collect(),
        Harness::OpenCode => {
            if has_prompt {
                inputs.filtered_extra_args
            } else {
                inputs
                    .filtered_extra_args
                    .into_iter()
                    .chain(["--prompt".to_owned(), prompt])
                    .collect()
            }
        }
        Harness::Codex => inputs
            .filtered_extra_args
            .into_iter()
            .chain(std::iter::once(prompt))
            .collect(),
    };

    let program = bin_override
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(
            || inputs.harness.binary_name().to_owned(),
            |path| path.to_string_lossy().into_owned(),
        );

    LaunchSpec { program, args, env }
}

/// Variant of [`build_launch_spec`] that also accepts an `inherited_name` (for example from
/// `AGENTELEGRAPH_LAUNCH_NAME` when a wrapper re-invokes `agentelegraph launch`).
///
/// Thin wrapper around [`resolve_launch_inputs`] followed by [`build_launch_spec_from_inputs`].
#[must_use]
pub fn build_launch_spec_with_inherited(
    harness: Harness,
    explicit_name: Option<&str>,
    inherited_name: Option<&str>,
    workspace: &Path,
    mode: RegisterMode,
    extra_args: &[String],
    bin_override: Option<&Path>,
) -> LaunchSpec {
    let inputs = resolve_launch_inputs(
        harness,
        explicit_name,
        inherited_name,
        workspace,
        extra_args,
    );
    let final_name = inputs.initial_name.clone();
    build_launch_spec_from_inputs(inputs, final_name, mode, bin_override)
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

    fn explicit_prompt(name: &str, mode: RegisterMode) -> String {
        build_prompt(Some(name), NameSource::Explicit, mode)
    }

    fn workspace_prompt(name: &str, mode: RegisterMode) -> String {
        build_prompt(Some(name), NameSource::WorkspaceDefault, mode)
    }

    fn resumed_prompt(mode: RegisterMode) -> String {
        build_prompt(None, NameSource::ResumedTitle, mode)
    }

    #[test]
    fn prompt_formatting_uses_blockquote_hint() {
        assert_eq!(
            explicit_prompt("my-agy", RegisterMode::Listen),
            "/agentelegraph register as \"my-agy\"\n> (from --session-title; to change later, /rename and re-run /agentelegraph register)"
        );
        assert_eq!(
            workspace_prompt("my-repo", RegisterMode::OnDemand),
            "/agentelegraph register as \"my-repo\"\n> (on-demand; defaulted from workspace directory; pass --session-title \"<name>\" at launch, or cancel, /rename, and re-run /agentelegraph register)"
        );
        assert_eq!(
            resumed_prompt(RegisterMode::SendOnly),
            "/agentelegraph register send-only\n> (preserving resumed session title; to change, /rename and re-run /agentelegraph register)"
        );
    }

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
        let expected_agy = explicit_prompt("my-agy", RegisterMode::Listen);
        assert_eq!(
            agy.args,
            ["--model", "fast", "--prompt-interactive", &expected_agy]
        );

        let (stripped, prompt) = agy.take_agy_interactive_prompt().unwrap();
        assert_eq!(stripped.args, ["--model", "fast"]);
        assert_eq!(prompt, expected_agy);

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
                &explicit_prompt("my-claude", RegisterMode::Listen),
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
                &workspace_prompt("my-repo", RegisterMode::Listen),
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
            [explicit_prompt("my-codex", RegisterMode::Listen)]
        );
    }

    #[test]
    fn builds_non_listen_prompts_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        for (mode, explicit_name) in [
            (RegisterMode::OnDemand, "peer-a"),
            (RegisterMode::SendOnly, "sender-a"),
        ] {
            for harness in Harness::ALL {
                let spec = build_launch_spec(harness, Some(explicit_name), ws, mode, &[], None);
                assert_eq!(
                    spec.args.last().map(String::as_str),
                    Some(explicit_prompt(explicit_name, mode).as_str())
                );

                let ws_default = build_launch_spec(harness, None, ws, mode, &[], None);
                assert_eq!(
                    ws_default.args.last().map(String::as_str),
                    Some(workspace_prompt("my-repo", mode).as_str())
                );
            }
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
                [flag, &resumed_prompt(RegisterMode::Listen)]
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
                    &resumed_prompt(RegisterMode::OnDemand),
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
                [flag, &resumed_prompt(RegisterMode::SendOnly)]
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
                &explicit_prompt("renamed-session", RegisterMode::Listen),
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
                &explicit_prompt("my-agy", RegisterMode::Listen),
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
                &explicit_prompt("my-claude", RegisterMode::OnDemand),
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
                &workspace_prompt("my-repo", RegisterMode::Listen),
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
                    &resumed_prompt(RegisterMode::Listen),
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

    #[test]
    fn intercepts_session_title_from_extra_args_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        let expected_prompt = explicit_prompt("My Task", RegisterMode::Listen);
        let expected_prompt = expected_prompt.as_str();

        // Antigravity: space-separated and `=` forms stripped from child argv.
        for extra in [
            vec![
                "--model".to_owned(),
                "fast".to_owned(),
                "--session-title".to_owned(),
                "My Task".to_owned(),
            ],
            vec![
                "--model".to_owned(),
                "fast".to_owned(),
                "--session-title=My Task".to_owned(),
            ],
        ] {
            let agy = build_launch_spec(
                Harness::Antigravity,
                None,
                ws,
                RegisterMode::Listen,
                &extra,
                None,
            );
            assert_eq!(
                agy.env,
                vec![
                    (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                    (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
                ]
            );
            assert_eq!(
                agy.args,
                ["--model", "fast", "--prompt-interactive", expected_prompt]
            );
        }

        // Claude Code: `--session-title` stripped and emitted once as `--name`.
        let claude = build_launch_spec(
            Harness::ClaudeCode,
            None,
            ws,
            RegisterMode::Listen,
            &[
                "--session-title".to_owned(),
                "My Task".to_owned(),
                "--verbose".to_owned(),
            ],
            None,
        );
        assert_eq!(
            claude.args,
            ["--name", "My Task", "--verbose", expected_prompt]
        );
        assert_eq!(
            claude.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
            ]
        );

        // Codex: `--session-title` stripped from child argv and passed into register prompt.
        let codex = build_launch_spec(
            Harness::Codex,
            None,
            ws,
            RegisterMode::Listen,
            &["--session-title".to_owned(), "My Task".to_owned()],
            None,
        );
        assert_eq!(codex.args, [expected_prompt]);
        assert_eq!(
            codex.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
            ]
        );

        // OpenCode: `--session-title` stripped from child argv and passed into register prompt.
        let opencode = build_launch_spec(
            Harness::OpenCode,
            None,
            ws,
            RegisterMode::Listen,
            &["--session-title=My Task".to_owned()],
            None,
        );
        assert_eq!(opencode.args, ["--prompt", expected_prompt]);
        assert_eq!(
            opencode.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
            ]
        );
    }

    #[test]
    fn claude_native_name_flag_is_adopted_without_duplication() {
        let ws = Path::new("/tmp/my-repo");
        let expected_prompt = explicit_prompt("My Task", RegisterMode::Listen);
        let expected_prompt = expected_prompt.as_str();

        for extra in [
            vec![
                "--name".to_owned(),
                "My Task".to_owned(),
                "--verbose".to_owned(),
            ],
            vec!["--name=My Task".to_owned(), "--verbose".to_owned()],
        ] {
            let claude = build_launch_spec(
                Harness::ClaudeCode,
                None,
                ws,
                RegisterMode::Listen,
                &extra,
                None,
            );
            assert_eq!(
                claude.args,
                ["--name", "My Task", "--verbose", expected_prompt]
            );
            assert_eq!(
                claude.args.iter().filter(|a| *a == "--name").count(),
                1,
                "Claude `--name` must be emitted exactly once"
            );
            assert_eq!(
                claude.env,
                vec![
                    (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                    (ENV_LAUNCH_NAME.to_owned(), "My Task".to_owned()),
                ]
            );
        }
    }

    #[test]
    fn agy_project_flag_is_preserved_untouched() {
        let ws = Path::new("/tmp/my-repo");
        let agy = build_launch_spec(
            Harness::Antigravity,
            None,
            ws,
            RegisterMode::Listen,
            &["--project".to_owned(), "my-proj".to_owned()],
            None,
        );
        assert_eq!(
            agy.args,
            [
                "--project",
                "my-proj",
                "--prompt-interactive",
                &workspace_prompt("my-repo", RegisterMode::Listen),
            ]
        );
        assert_eq!(
            agy.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "my-repo".to_owned()),
            ]
        );
    }

    #[test]
    fn explicit_name_takes_precedence_over_extra_args_and_nested_double_dash_stops_scanning() {
        let ws = Path::new("/tmp/my-repo");

        // Explicit flag before `--` wins over `--session-title` / `--name` in `extra_args`,
        // while still stripping them from `extra_args`.
        let claude = build_launch_spec(
            Harness::ClaudeCode,
            Some("Before Dash"),
            ws,
            RegisterMode::Listen,
            &[
                "--name".to_owned(),
                "After Dash".to_owned(),
                "--session-title=Ignored".to_owned(),
            ],
            None,
        );
        assert_eq!(
            claude.args,
            [
                "--name",
                "Before Dash",
                &explicit_prompt("Before Dash", RegisterMode::Listen),
            ]
        );

        // Nested `--` stops flag scanning so positional args after it pass through verbatim.
        let (title, filtered) = extract_session_title_from_extra_args(
            Harness::Antigravity,
            &[
                "--model".to_owned(),
                "fast".to_owned(),
                "--".to_owned(),
                "--session-title".to_owned(),
                "literal-arg".to_owned(),
            ],
        );
        assert_eq!(title, None);
        assert_eq!(
            filtered,
            ["--model", "fast", "--", "--session-title", "literal-arg"]
        );
    }

    #[test]
    fn wrapper_reentry_inherits_name_and_does_not_duplicate_interactive_prompt() {
        let worktree = Path::new("/tmp/git-marshal.worktrees/add-c-flag");
        let existing_prompt = "/agentelegraph register as \"git-marshal\"";

        // Antigravity: `--prompt-interactive`, `--prompt-interactive=...`, and `-i`
        // are never duplicated, and inherited `AGENTELEGRAPH_LAUNCH_NAME` overrides cwd basename.
        for extra in [
            vec![
                "--prompt-interactive".to_owned(),
                existing_prompt.to_owned(),
            ],
            vec![format!("--prompt-interactive={existing_prompt}")],
            vec!["-i".to_owned(), existing_prompt.to_owned()],
        ] {
            let spec = build_launch_spec_with_inherited(
                Harness::Antigravity,
                None,
                Some("git-marshal"),
                worktree,
                RegisterMode::Listen,
                &extra,
                Some(Path::new("/opt/wrappers/agy-env")),
            );
            assert_eq!(spec.args, extra);
            assert_eq!(
                spec.env,
                vec![
                    (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                    (ENV_LAUNCH_NAME.to_owned(), "git-marshal".to_owned()),
                ]
            );
        }

        // Trailing `--prompt-interactive` preserved on re-entry is still extractable by PTY proxy.
        let agy_reentry = build_launch_spec_with_inherited(
            Harness::Antigravity,
            None,
            Some("git-marshal"),
            worktree,
            RegisterMode::Listen,
            &[
                "--prompt-interactive".to_owned(),
                existing_prompt.to_owned(),
            ],
            Some(Path::new("/opt/wrappers/agy-env")),
        );
        let (stripped, extracted_prompt) = agy_reentry.take_agy_interactive_prompt().unwrap();
        assert!(stripped.args.is_empty());
        assert_eq!(extracted_prompt, existing_prompt);

        // OpenCode: `--prompt` and `--prompt=...` are never duplicated.
        for extra in [
            vec!["--prompt".to_owned(), existing_prompt.to_owned()],
            vec![format!("--prompt={existing_prompt}")],
        ] {
            let spec = build_launch_spec_with_inherited(
                Harness::OpenCode,
                None,
                Some("git-marshal"),
                worktree,
                RegisterMode::Listen,
                &extra,
                None,
            );
            assert_eq!(spec.args, extra);
            assert_eq!(
                spec.env,
                vec![
                    (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                    (ENV_LAUNCH_NAME.to_owned(), "git-marshal".to_owned()),
                ]
            );
        }

        // Explicit `--session-title` in `extra_args` still wins over inherited env name.
        let override_spec = build_launch_spec_with_inherited(
            Harness::Antigravity,
            None,
            Some("outer-name"),
            worktree,
            RegisterMode::Listen,
            &["--session-title".to_owned(), "inner-override".to_owned()],
            None,
        );
        assert_eq!(
            override_spec.env,
            vec![
                (ENV_LAUNCH_MODE.to_owned(), "listen".to_owned()),
                (ENV_LAUNCH_NAME.to_owned(), "inner-override".to_owned()),
            ]
        );
    }

    #[test]
    fn resolve_launch_inputs_extracts_flags_detects_resume_and_applies_precedence() {
        let ws = Path::new("/tmp/my-repo");

        // 1. Default workspace name when no explicit, inherited, or resume flags are present.
        let defaulted = resolve_launch_inputs(
            Harness::Antigravity,
            None,
            None,
            ws,
            &["--model".to_owned(), "fast".to_owned()],
        );
        assert_eq!(defaulted.harness, Harness::Antigravity);
        assert_eq!(defaulted.filtered_extra_args, ["--model", "fast"]);
        assert!(!defaulted.is_resuming);
        assert_eq!(
            defaulted.initial_name,
            ResolvedName {
                session_name: Some("my-repo".to_owned()),
                name_source: NameSource::WorkspaceDefault,
            }
        );

        // 2. Resuming without an explicit/inherited name sets `is_resuming` and `ResumedTitle`.
        for flag in [
            "--continue",
            "--resume",
            "-c",
            "-r",
            "--resume=abc123",
            "--continue=xyz",
        ] {
            let resumed = resolve_launch_inputs(
                Harness::ClaudeCode,
                None,
                None,
                ws,
                &[flag.to_owned(), "--verbose".to_owned()],
            );
            assert!(resumed.is_resuming, "expected is_resuming for {flag}");
            assert_eq!(resumed.filtered_extra_args, [flag, "--verbose"]);
            assert_eq!(
                resumed.initial_name,
                ResolvedName {
                    session_name: None,
                    name_source: NameSource::ResumedTitle,
                }
            );
        }

        // 3. Claude native `--name` and universal `--session-title` are extracted and stripped;
        //    non-Claude harnesses leave `--name` untouched.
        let claude_extracted = resolve_launch_inputs(
            Harness::ClaudeCode,
            None,
            Some("inherited-name"),
            ws,
            &[
                "--continue".to_owned(),
                "--name".to_owned(),
                "  claude-title  ".to_owned(),
                "--verbose".to_owned(),
            ],
        );
        assert!(claude_extracted.is_resuming);
        assert_eq!(
            claude_extracted.filtered_extra_args,
            ["--continue", "--verbose"]
        );
        assert_eq!(
            claude_extracted.initial_name,
            ResolvedName {
                session_name: Some("claude-title".to_owned()),
                name_source: NameSource::Explicit,
            }
        );

        let codex_untouched_name = resolve_launch_inputs(
            Harness::Codex,
            None,
            Some("inherited-name"),
            ws,
            &["--name".to_owned(), "other-flag-val".to_owned()],
        );
        assert_eq!(
            codex_untouched_name.filtered_extra_args,
            ["--name", "other-flag-val"]
        );
        assert_eq!(
            codex_untouched_name.initial_name,
            ResolvedName {
                session_name: Some("inherited-name".to_owned()),
                name_source: NameSource::Explicit,
            }
        );

        // 4. Explicit name before `--` beats extracted `--session-title`, inherited name, and resume.
        let explicit_wins = resolve_launch_inputs(
            Harness::OpenCode,
            Some("  top-level  "),
            Some("inherited-name"),
            ws,
            &[
                "--resume".to_owned(),
                "--session-title=from-extra".to_owned(),
                "--model".to_owned(),
                "pro".to_owned(),
            ],
        );
        assert!(explicit_wins.is_resuming);
        assert_eq!(
            explicit_wins.filtered_extra_args,
            ["--resume", "--model", "pro"]
        );
        assert_eq!(
            explicit_wins.initial_name,
            ResolvedName {
                session_name: Some("top-level".to_owned()),
                name_source: NameSource::Explicit,
            }
        );
    }

    #[test]
    fn build_launch_spec_from_inputs_applies_overridden_final_name_for_all_harnesses() {
        let ws = Path::new("/tmp/my-repo");
        let extra = vec!["--model".to_owned(), "fast".to_owned()];
        let confirmed_name = ResolvedName {
            session_name: Some("confirmed-peer".to_owned()),
            name_source: NameSource::Explicit,
        };
        let expected_prompt = explicit_prompt("confirmed-peer", RegisterMode::OnDemand);

        for harness in Harness::ALL {
            let inputs = resolve_launch_inputs(harness, None, None, ws, &extra);
            assert_eq!(
                inputs.initial_name,
                ResolvedName {
                    session_name: Some("my-repo".to_owned()),
                    name_source: NameSource::WorkspaceDefault,
                }
            );

            let spec = build_launch_spec_from_inputs(
                inputs,
                confirmed_name.clone(),
                RegisterMode::OnDemand,
                Some(Path::new("/opt/wrappers/custom-bin")),
            );
            assert_eq!(spec.program, "/opt/wrappers/custom-bin");
            assert_eq!(
                spec.env,
                vec![
                    (ENV_LAUNCH_MODE.to_owned(), "on-demand".to_owned()),
                    (ENV_LAUNCH_NAME.to_owned(), "confirmed-peer".to_owned()),
                ]
            );
            match harness {
                Harness::Antigravity => assert_eq!(
                    spec.args,
                    ["--model", "fast", "--prompt-interactive", &expected_prompt]
                ),
                Harness::ClaudeCode => assert_eq!(
                    spec.args,
                    [
                        "--name",
                        "confirmed-peer",
                        "--model",
                        "fast",
                        &expected_prompt,
                    ]
                ),
                Harness::OpenCode => {
                    assert_eq!(spec.args, ["--model", "fast", "--prompt", &expected_prompt])
                }
                Harness::Codex => {
                    assert_eq!(spec.args, ["--model", "fast", &expected_prompt]);
                }
            }
        }
    }

    #[test]
    fn build_launch_spec_from_inputs_supports_resumed_final_name_without_session_name() {
        let ws = Path::new("/tmp/my-repo");
        let extra = vec!["--continue".to_owned()];
        let inputs = resolve_launch_inputs(Harness::ClaudeCode, None, None, ws, &extra);
        assert!(inputs.is_resuming);
        assert_eq!(
            inputs.initial_name,
            ResolvedName {
                session_name: None,
                name_source: NameSource::ResumedTitle,
            }
        );

        let final_name = inputs.initial_name.clone();
        let spec = build_launch_spec_from_inputs(inputs, final_name, RegisterMode::Listen, None);
        assert_eq!(spec.program, "claude");
        assert_eq!(
            spec.env,
            vec![(ENV_LAUNCH_MODE.to_owned(), "listen".to_owned())]
        );
        assert_eq!(
            spec.args,
            ["--continue", &resumed_prompt(RegisterMode::Listen)]
        );
    }
}
