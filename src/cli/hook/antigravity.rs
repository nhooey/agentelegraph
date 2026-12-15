//! Antigravity CLI hook subcommand entrypoints.

use std::io::{Read, Write};
use std::process::ExitCode;

use agentelegraph::hooks::antigravity;
use agentelegraph::launch::{ENV_LAUNCH_MODE, sync_mux_title_from_env};
use agentelegraph::util::now_unix_ms;
use agentelegraph::util::xdg::read_non_empty_env;

use super::stdin::{read_process_stdin_async, read_stdin_or_report};

pub(super) async fn run_session_start() -> ExitCode {
    let Some(input) = read_process_stdin_async().await else {
        return ExitCode::FAILURE;
    };
    let env = antigravity::AntigravitySessionStartEnv::from_env();
    let outcome = antigravity::handle_session_start(&input, &env).await;
    if let Some(title) = outcome.mux_title.as_deref() {
        sync_mux_title_from_env(title);
    }
    println!("{}", outcome.hook_output);
    ExitCode::SUCCESS
}

pub(super) async fn run_pre_register() -> ExitCode {
    let Some(input) = read_process_stdin_async().await else {
        return ExitCode::FAILURE;
    };
    let stdin_conv_id = antigravity::extract_payload_conversation_id(&input);
    let env = antigravity::ConversationServiceEnv::from_env_with_fallback_conversation_id(
        stdin_conv_id.as_deref(),
    );
    let state_dir = antigravity::default_state_dir();
    let env_conv_id = read_non_empty_env("ANTIGRAVITY_CONVERSATION_ID");
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|p| p.to_str().map(ToOwned::to_owned));
    let launch_mode = read_non_empty_env(ENV_LAUNCH_MODE);
    let context = antigravity::AntigravityPreRegisterContext {
        workspace: cwd.as_deref(),
        launch_mode: launch_mode.as_deref(),
    };
    match antigravity::evaluate_pre_register_with_context(
        &input,
        env.as_ref(),
        state_dir.as_deref(),
        env_conv_id.as_deref(),
        &context,
        now_unix_ms(),
    )
    .await
    {
        Ok(outcome) => {
            if let Some(title) = outcome.resolved_title.as_deref() {
                sync_mux_title_from_env(title);
            }
            println!("{}", outcome.decision.to_antigravity_pre_tool_use_json());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("hook error: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(super) async fn run_prompt_submit() -> ExitCode {
    let Some(input) = read_process_stdin_async().await else {
        return ExitCode::FAILURE;
    };
    let env = antigravity::AntigravityPromptSubmitEnv::from_env();
    let outcome = antigravity::handle_prompt_submit(&input, &env).await;
    if let Some(title) = outcome.mux_title.as_deref() {
        sync_mux_title_from_env(title);
    }
    println!("{}", outcome.hook_output);
    ExitCode::SUCCESS
}

pub(super) fn run_post_register(
    reader: &mut impl Read,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    let Some(input) = read_stdin_or_report(reader, stderr) else {
        return ExitCode::FAILURE;
    };
    let state_dir = antigravity::default_state_dir();
    let env_conv_id = read_non_empty_env("ANTIGRAVITY_CONVERSATION_ID");
    let surface_key = antigravity::resolve_surface_key_from_env();
    let cwd = std::env::current_dir().ok();
    if let Some(outcome) = antigravity::evaluate_post_register_with_surface(
        &input,
        state_dir.as_deref(),
        env_conv_id.as_deref(),
        surface_key.as_deref(),
        cwd.as_deref(),
        now_unix_ms(),
    ) {
        sync_mux_title_from_env(&outcome.registered_session_id);
        let _ = writeln!(stdout, "{}", outcome.hook_output);
    } else {
        let _ = writeln!(stdout, "{{}}");
    }
    ExitCode::SUCCESS
}
