//! Thin launcher (`agentelegraph launch`) that boots a user's existing AI CLI
//! from `PATH` directly into a pre-named, ready-to-receive `agentelegraph` session.

pub mod exit_banner;
pub mod inputs;
pub mod mux_metadata;
pub mod mux_title;
pub mod prompt;
#[cfg(unix)]
pub mod pty;
pub mod stream_matcher;
#[cfg(test)]
mod tests;

use std::path::Path;

use crate::core::HarnessLaunchArgInput;
pub use crate::core::{Harness, RegisterMode};
pub use exit_banner::{
    AGY_CONVERSATION_CMD_PREFIX, AGY_EXIT_BANNER, AGY_PROMPT_READY_MARKERS, ExitBannerWatcher,
    PromptReadyWatcher,
};
pub use inputs::{
    LaunchInputs, NameSource, ResolvedName, default_session_name,
    extract_no_agentelegraph_from_extra_args, extract_session_title_from_extra_args,
    has_existing_prompt_arg, is_disable_env_value, is_resuming_session, resolve_launch_inputs,
    rewrite_agy_continue_arg, strip_universal_session_title_from_extra_args,
};
pub use mux_metadata::{
    MUX_PANE_METADATA_ENV_MAP, collect_mux_pane_metadata_from_env, collect_mux_pane_metadata_with,
    mux_pane_env_overrides_from_env, mux_pane_env_overrides_with,
};
pub use mux_title::{
    DEFAULT_MUX_COMMAND_TIMEOUT, ENV_TMUX, ENV_TMUX_PANE, MuxCommand, MuxEnv, MuxTitleAction,
    MuxTitleOptions, MuxTitleSink, SystemMuxTitleSink, apply_mux_title_action,
    apply_mux_title_action_async, format_osc2_sequence, plan_mux_title_sync, sync_mux_title,
    sync_mux_title_async, sync_mux_title_from_env, sync_mux_title_from_env_async,
    sync_mux_title_with,
};
pub use prompt::{
    PromptDecision, PromptEligibilityInput, SessionNamePrompt, TtyPromptOutcome,
    expand_name_shorthand, format_collision_notice, format_prompt_header,
    format_prompted_session_name, has_session_collision, is_tty_available,
    next_available_session_name, prompt_session_name_on_tty, prompt_session_name_with_io,
    should_prompt_for_name, should_query_broker_for_prompt,
};
#[cfg(unix)]
pub use pty::{
    DEFAULT_MCP_READY_FALLBACK_TIMEOUT, ENV_MCP_READY_FALLBACK_MS, PromptOrigin, PtyCancelContext,
    PtyPromptInjection, cancel_agy_session_waiters, cancel_agy_session_waiters_with_state_dir,
    resolve_mcp_ready_fallback_timeout, run_pty_launch, should_use_pty_proxy,
    snapshot_mcp_tools_listed_count,
};
pub use stream_matcher::{AnyNeedle, SingleNeedle, StreamMatcher, StreamPredicate};

/// Environment variable that disables `agentelegraph launch` wrapping when set to a truthy value
/// (`1`, `true`, `yes`, or `on`), bypassing broker lookup, prompts, PTY proxy, and registration.
pub const ENV_DISABLE: &str = "AGENTELEGRAPH_DISABLE";
/// Environment variable carrying the structured registration mode from `agentelegraph launch`.
pub const ENV_LAUNCH_MODE: &str = "AGENTELEGRAPH_LAUNCH_MODE";
/// Environment variable carrying the resolved session name from `agentelegraph launch`
/// (set when an explicit `--session-title`/`--name` or non-resume workspace default applies).
pub const ENV_LAUNCH_NAME: &str = "AGENTELEGRAPH_LAUNCH_NAME";
/// Environment variable carrying a unique per-launch token when `agentelegraph launch agy`
/// resumes an existing conversation (`--continue` / `--resume` / `--conversation`), allowing
/// `PreInvocation` to pre-register once even if `agy` supplies a stale prior-turn `lastUserInput`.
pub const ENV_LAUNCH_RESUME_TOKEN: &str = "AGENTELEGRAPH_LAUNCH_RESUME_TOKEN";

/// Concrete command line and environment overrides computed for launching a harness
/// (either from `PATH` or an explicit `--bin` path).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Inherited environment variable names to remove before spawning or execing the child.
    pub env_remove: Vec<String>,
}

/// Returns inherited environment variable names to scrub before launching `harness`.
///
/// On fresh (non-resume) launches, returns [`crate::core::HarnessAdapter::fresh_launch_scrub_env_vars`]
/// so a nested session cannot inherit its parent's native thread or session identity; on
/// resumed launches, returns an empty slice so the resumed session preserves its context.
#[must_use]
pub fn launch_scrub_env_vars(harness: Harness, is_resuming: bool) -> &'static [&'static str] {
    if is_resuming {
        &[]
    } else {
        harness.adapter().fresh_launch_scrub_env_vars()
    }
}

impl LaunchSpec {
    /// For `Harness::Antigravity` launches, strips any interactive prompt flag
    /// (`--prompt-interactive <val>`, `--prompt-interactive=<val>`, `-i <val>`, or
    /// `-i=<val>`) appearing before a literal `--` separator anywhere in `args`, and
    /// returns `(spec_without_prompt, prompt)` so the PTY proxy can inject `prompt`
    /// deterministically at most once after MCP `tools/list`.
    ///
    /// If multiple interactive prompt flags appear before `--`, all are stripped from
    /// `spec_without_prompt` and the last extracted value wins.
    #[must_use]
    pub fn take_agy_interactive_prompt(&self) -> Option<(Self, String)> {
        let mut extracted: Option<String> = None;
        let mut filtered = Vec::with_capacity(self.args.len());
        let mut iter = self.args.iter();

        while let Some(arg) = iter.next() {
            if arg == "--" {
                filtered.push(arg.clone());
                filtered.extend(iter.cloned());
                break;
            }
            if arg == "--prompt-interactive" || arg == "-i" {
                if let Some(value) = iter.next() {
                    extracted = Some(value.clone());
                }
                continue;
            }
            if let Some(value) = arg
                .strip_prefix("--prompt-interactive=")
                .or_else(|| arg.strip_prefix("-i="))
            {
                extracted = Some(value.to_owned());
                continue;
            }
            filtered.push(arg.clone());
        }

        let prompt = extracted?;
        let mut stripped = self.clone();
        stripped.args = filtered;
        Some((stripped, prompt))
    }

    /// Appends safe multiplexer pane environment overrides (`TMUX_PANE`)
    /// that are not already present in `self.env`.
    pub fn propagate_mux_pane_env(&mut self, overrides: &[(String, String)]) {
        for (key, value) in overrides {
            if !self.env.iter().any(|(existing, _)| existing == key) {
                self.env.push((key.clone(), value.clone()));
            }
        }
    }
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
                "{mode_prefix}defaulted from workspace directory; pass --session-title \"<name>\" | --no-agentelegraph at launch, or cancel, /rename, and re-run {REGISTER_CMD}"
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

/// Builds the exact program and argument vector to launch `harness` in the requested mode.
///
/// Session title precedence:
/// 1. Explicit `explicit_name` (`--session-title` / `--name` passed before `--`)
/// 2. `--session-title` (all harnesses) or native `--name` (Claude Code only) intercepted
///    from `extra_args` (last non-empty wins; stripped from forwarded args)
/// 3. When neither is given and `extra_args` resumes an existing conversation
///    (`--continue`, `--resume`, `--conversation`, `-c`, or `-r`), no session name is forced so the resumed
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

/// Controls startup prompt injection per harness when programmatic pre-registration is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchPromptOptions {
    /// When `true` (from `launch.hook_pre_register`), omits redundant Turn 1
    /// `/agentelegraph register` prompts for harnesses whose native hooks or plugins
    /// pre-register over HTTP (`Antigravity` and `ClaudeCode` in `on-demand` / `send-only`,
    /// and `OpenCode` across all modes).
    pub pre_registration_enabled: bool,
    /// When `true`, indicates `agentelegraph launch` already pre-registered the session
    /// over HTTP before `exec` (for harnesses where
    /// [`crate::core::HarnessAdapter::supports_launch_pre_register`] is `true`), omitting
    /// the startup prompt for `on-demand` / `send-only` and emitting a minimal context hint
    /// for `listen`.
    pub pre_registered_before_exec: bool,
}

impl Default for LaunchPromptOptions {
    fn default() -> Self {
        Self {
            pre_registration_enabled: true,
            pre_registered_before_exec: false,
        }
    }
}

/// Returns whether `agentelegraph launch` should inject a Turn 1 `/agentelegraph register`
/// prompt for `(harness, mode)` given `options`.
#[must_use]
pub fn should_inject_register_prompt(
    harness: Harness,
    mode: RegisterMode,
    options: LaunchPromptOptions,
) -> bool {
    harness.adapter().should_inject_register_prompt(
        mode,
        options.pre_registration_enabled,
        options.pre_registered_before_exec,
    )
}

fn build_pre_registered_hint(session_name: Option<&str>) -> String {
    match session_name {
        Some(name) => format!(
            "agentelegraph session {name:?} is pre-registered in listen mode; call `wait` when polling for inbound peer messages."
        ),
        None => "agentelegraph session is pre-registered in listen mode; call `wait` when polling for inbound peer messages.".to_owned(),
    }
}

/// Assembles a concrete [`LaunchSpec`] from previously resolved [`LaunchInputs`] and a
/// finalized [`ResolvedName`] using default [`LaunchPromptOptions`] (pre-registration enabled).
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
    build_launch_spec_from_inputs_with_options(
        inputs,
        final_name,
        mode,
        bin_override,
        LaunchPromptOptions::default(),
    )
}

/// Assembles a concrete [`LaunchSpec`] from previously resolved [`LaunchInputs`],
/// [`ResolvedName`], and explicit [`LaunchPromptOptions`].
#[must_use]
pub fn build_launch_spec_from_inputs_with_options(
    inputs: LaunchInputs,
    final_name: ResolvedName,
    mode: RegisterMode,
    bin_override: Option<&Path>,
    options: LaunchPromptOptions,
) -> LaunchSpec {
    let prompt = build_prompt(
        final_name.session_name.as_deref(),
        final_name.name_source,
        mode,
    );
    let inject_register_prompt = should_inject_register_prompt(inputs.harness, mode, options);
    let env = std::iter::once((ENV_LAUNCH_MODE.to_owned(), mode.as_str().to_owned()))
        .chain(
            final_name
                .session_name
                .as_ref()
                .map(|name| (ENV_LAUNCH_NAME.to_owned(), name.clone())),
        )
        .collect();

    let has_existing_prompt = has_existing_prompt_arg(inputs.harness, &inputs.filtered_extra_args);
    let pre_registered_hint = build_pre_registered_hint(final_name.session_name.as_deref());
    let args = inputs
        .harness
        .adapter()
        .build_launch_args(HarnessLaunchArgInput {
            filtered_extra_args: inputs.filtered_extra_args,
            session_name: final_name.session_name,
            mode,
            prompt,
            has_existing_prompt,
            inject_register_prompt,
            pre_registered_hint: &pre_registered_hint,
        });

    let program = resolve_launch_program(inputs.harness, bin_override);
    let env_remove = launch_scrub_env_vars(inputs.harness, inputs.is_resuming)
        .iter()
        .map(|&key| key.to_owned())
        .collect();

    LaunchSpec {
        program,
        args,
        env,
        env_remove,
    }
}

fn resolve_launch_program(harness: Harness, bin_override: Option<&Path>) -> String {
    bin_override
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(
            || harness.binary_name().to_owned(),
            |path| path.to_string_lossy().into_owned(),
        )
}

/// Builds a direct [`LaunchSpec`] that bypasses `agentelegraph` completely:
/// strips `--no-agentelegraph`, `--no-register`, and `--session-title` before `--`,
/// injects no `/agentelegraph register` prompt, sets `AGENTELEGRAPH_DISABLE=1` so child
/// harness hooks short-circuit cleanly, and sets no `AGENTELEGRAPH_LAUNCH_*` env vars.
#[must_use]
pub fn build_direct_launch_spec(
    harness: Harness,
    extra_args: &[String],
    bin_override: Option<&Path>,
) -> LaunchSpec {
    let (_, without_bypass) = extract_no_agentelegraph_from_extra_args(extra_args);
    let filtered_args = strip_universal_session_title_from_extra_args(&without_bypass);
    let env_remove = launch_scrub_env_vars(harness, is_resuming_session(&filtered_args))
        .iter()
        .map(|&key| key.to_owned())
        .collect();
    LaunchSpec {
        program: resolve_launch_program(harness, bin_override),
        args: filtered_args,
        env: vec![(ENV_DISABLE.to_owned(), "1".to_owned())],
        env_remove,
    }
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
    exec_launch_with_scrub(spec, false)
}

/// Executes a bypassed direct `spec`, additionally scrubbing any inherited
/// `AGENTELEGRAPH_LAUNCH_MODE`, `AGENTELEGRAPH_LAUNCH_NAME`, and
/// `AGENTELEGRAPH_LAUNCH_RESUME_TOKEN` environment variables
/// so child harnesses and hooks do not see stale registration context.
pub fn exec_direct_launch(spec: &LaunchSpec) -> Result<std::process::ExitCode, std::io::Error> {
    exec_launch_with_scrub(spec, true)
}

/// Builds the `std::process::Command` for `spec`, applying `env_remove` (and optional
/// `AGENTELEGRAPH_LAUNCH_*` scrubbing) before explicit `spec.env` overrides.
#[must_use]
pub fn build_launch_command(spec: &LaunchSpec, scrub_launch_env: bool) -> std::process::Command {
    let mut cmd = std::process::Command::new(&spec.program);
    cmd.args(&spec.args);
    if scrub_launch_env {
        cmd.env_remove(ENV_LAUNCH_MODE);
        cmd.env_remove(ENV_LAUNCH_NAME);
        cmd.env_remove(ENV_LAUNCH_RESUME_TOKEN);
    }
    for key in &spec.env_remove {
        cmd.env_remove(key);
    }
    for (key, value) in &spec.env {
        cmd.env(key, value);
    }
    cmd
}

fn exec_launch_with_scrub(
    spec: &LaunchSpec,
    scrub_launch_env: bool,
) -> Result<std::process::ExitCode, std::io::Error> {
    let mut cmd = build_launch_command(spec, scrub_launch_env);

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
