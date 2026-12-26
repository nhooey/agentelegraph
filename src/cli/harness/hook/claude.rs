//! Claude Code CLI hook subcommand entrypoints.

use std::io::{Read, Write};
use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, load_from_environment, load_shipped_defaults};
use agentelegraph::hooks::{HookDecision, claude, timing};
use agentelegraph::launch::{sync_mux_title_from_env, sync_mux_title_from_env_async};
use agentelegraph::util::now_unix_ms;

use super::is_hooks_disabled_from_env;
use super::stdin::{read_process_stdin_async, read_stdin_or_report};

pub(super) async fn run_session_start() -> ExitCode {
    if is_hooks_disabled_from_env() {
        return ExitCode::SUCCESS;
    }
    let Some(input) = read_process_stdin_async().await else {
        return ExitCode::FAILURE;
    };
    let env = claude::ClaudeHookEnv::from_env();
    let outcome = claude::handle_session_start_with_env(&input, &env).await;
    if let Some(title) = outcome.mux_title.as_deref() {
        sync_mux_title_from_env_async(title).await;
    }
    if let Some(json_out) = outcome.hook_output {
        println!("{json_out}");
    }
    ExitCode::SUCCESS
}

pub(super) async fn run_prompt_submit() -> ExitCode {
    if is_hooks_disabled_from_env() {
        return ExitCode::SUCCESS;
    }
    let Some(input) = read_process_stdin_async().await else {
        return ExitCode::FAILURE;
    };
    let dir = timing::default_register_timing_dir();
    let env = claude::ClaudeHookEnv::from_env();
    let outcome =
        claude::handle_prompt_submit_with_env(&input, dir.as_deref(), &env, now_unix_ms()).await;
    if let Some(title) = outcome.mux_title.as_deref() {
        sync_mux_title_from_env_async(title).await;
    }
    if let Some(json_out) = outcome.hook_output {
        println!("{json_out}");
    }
    ExitCode::SUCCESS
}

pub(super) fn run_pre_register(
    reader: &mut impl Read,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    if is_hooks_disabled_from_env() {
        return ExitCode::SUCCESS;
    }
    let Some(input) = read_stdin_or_report(reader, stderr) else {
        return ExitCode::FAILURE;
    };
    let env = claude::ClaudeHookEnv::from_env();
    match claude::evaluate_pre_register_with_env(&input, &env) {
        Ok(decision) => emit_hook_decision(&decision, stdout),
        Err(err) => {
            let _ = writeln!(stderr, "hook error: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(super) fn run_post_register(
    reader: &mut impl Read,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    if is_hooks_disabled_from_env() {
        return ExitCode::SUCCESS;
    }
    let Some(input) = read_stdin_or_report(reader, stderr) else {
        return ExitCode::FAILURE;
    };
    let env = claude::ClaudeHookEnv::from_env();
    let display_fmt = load_from_environment(None, &FlagOverrides::default())
        .or_else(|_| load_shipped_defaults())
        .ok()
        .map(|effective| effective.config.display);
    if let Some(outcome) =
        claude::evaluate_post_register_outcome_with_style(&input, &env, display_fmt.as_ref())
    {
        sync_mux_title_from_env(&outcome.registered_session_id);
        if let Some(json_out) = outcome.hook_output {
            let _ = writeln!(stdout, "{json_out}");
        }
    }
    ExitCode::SUCCESS
}

pub(super) fn run_post_wait_for_message(
    reader: &mut impl Read,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    if is_hooks_disabled_from_env() {
        return ExitCode::SUCCESS;
    }
    let Some(input) = read_stdin_or_report(reader, stderr) else {
        return ExitCode::FAILURE;
    };
    let display_fmt = match load_from_environment(None, &FlagOverrides::default()) {
        Ok(effective) => effective.config.display,
        Err(err) => {
            let _ = writeln!(
                stderr,
                "hook warning: failed to load config ({err}); using shipped defaults"
            );
            match load_shipped_defaults() {
                Ok(effective) => effective.config.display,
                Err(defaults_err) => {
                    let _ = writeln!(
                        stderr,
                        "hook error: failed to load shipped defaults: {defaults_err}"
                    );
                    return ExitCode::FAILURE;
                }
            }
        }
    };
    if let Some(json_out) = claude::evaluate_post_wait_for_message_with_style(&input, &display_fmt)
    {
        let _ = writeln!(stdout, "{json_out}");
    }
    ExitCode::SUCCESS
}

fn emit_hook_decision(decision: &HookDecision, stdout: &mut impl Write) -> ExitCode {
    if let Some(json_out) = decision.to_pre_tool_use_json() {
        let _ = writeln!(stdout, "{json_out}");
    }
    ExitCode::SUCCESS
}
