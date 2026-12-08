use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, load_from_environment, load_shipped_defaults};
use agentelegraph::hooks::{HookDecision, antigravity, claude, codex, timing};
use agentelegraph::launch::sync_mux_title_from_env;
use agentelegraph::util::now_unix_ms;
use agentelegraph::util::xdg::read_non_empty_env;

use super::HookCommand;

enum SyncHookAction {
    ClaudeSessionStart,
    ClaudePromptSubmit,
    ClaudePreRegister,
    ClaudePostRegister,
    ClaudePostWaitForMessage,
    AntigravityPromptSubmit,
    AntigravityPostRegister,
    CodexCheckSession {
        rollout: PathBuf,
        session_id: String,
    },
}

pub async fn run(action: HookCommand) -> ExitCode {
    match action {
        HookCommand::AntigravitySessionStart => run_antigravity_session_start().await,
        HookCommand::AntigravityPreRegister => run_antigravity_pre_register().await,
        HookCommand::AntigravityPostRegister => run_sync(SyncHookAction::AntigravityPostRegister),
        HookCommand::ClaudeSessionStart => run_sync(SyncHookAction::ClaudeSessionStart),
        HookCommand::ClaudePromptSubmit => run_sync(SyncHookAction::ClaudePromptSubmit),
        HookCommand::ClaudePreRegister => run_sync(SyncHookAction::ClaudePreRegister),
        HookCommand::ClaudePostRegister => run_sync(SyncHookAction::ClaudePostRegister),
        HookCommand::ClaudePostWaitForMessage => run_sync(SyncHookAction::ClaudePostWaitForMessage),
        HookCommand::AntigravityPromptSubmit => run_sync(SyncHookAction::AntigravityPromptSubmit),
        HookCommand::CodexCheckSession {
            rollout,
            session_id,
        } => run_sync(SyncHookAction::CodexCheckSession {
            rollout,
            session_id,
        }),
    }
}

fn read_stdin(reader: &mut impl Read) -> Result<String, std::io::Error> {
    let mut input = String::new();
    reader.read_to_string(&mut input)?;
    Ok(input)
}

fn read_process_stdin() -> Result<String, std::io::Error> {
    let stdin = std::io::stdin();
    let mut handle = stdin.lock();
    read_stdin(&mut handle)
}

async fn run_antigravity_session_start() -> ExitCode {
    let input = match tokio::task::spawn_blocking(read_process_stdin).await {
        Ok(Ok(input)) => input,
        Ok(Err(err)) => {
            eprintln!("hook error: failed to read stdin: {err}");
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("hook error: stdin reader task failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let env = antigravity::AntigravitySessionStartEnv::from_env();
    let outcome = antigravity::handle_session_start(&input, &env).await;
    if let Some(title) = outcome.mux_title.as_deref() {
        sync_mux_title_from_env(title);
    }
    println!("{}", outcome.hook_output);
    ExitCode::SUCCESS
}

async fn run_antigravity_pre_register() -> ExitCode {
    let input = match tokio::task::spawn_blocking(read_process_stdin).await {
        Ok(Ok(input)) => input,
        Ok(Err(err)) => {
            eprintln!("hook error: failed to read stdin: {err}");
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("hook error: stdin reader task failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    let stdin_conv_id = antigravity::extract_payload_conversation_id(&input);
    let env = antigravity::ConversationServiceEnv::from_env_with_fallback_conversation_id(
        stdin_conv_id.as_deref(),
    );
    let state_dir = antigravity::default_state_dir();
    let env_conv_id = read_non_empty_env("ANTIGRAVITY_CONVERSATION_ID");
    match antigravity::evaluate_pre_register_with_state(
        &input,
        env.as_ref(),
        state_dir.as_deref(),
        env_conv_id.as_deref(),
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

fn run_sync(action: SyncHookAction) -> ExitCode {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let mut reader = stdin.lock();
    let mut out = stdout.lock();
    let mut err = stderr.lock();
    run_sync_with_io(action, &mut reader, &mut out, &mut err)
}

fn run_sync_with_io(
    action: SyncHookAction,
    reader: &mut impl Read,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    match action {
        SyncHookAction::ClaudeSessionStart => {
            let input = match read_stdin(reader) {
                Ok(input) => input,
                Err(err) => {
                    let _ = writeln!(stderr, "hook error: failed to read stdin: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let env = claude::ClaudeHookEnv::from_env();
            if let Some(json_out) = claude::evaluate_session_start_with_env(&input, &env) {
                let _ = writeln!(stdout, "{json_out}");
            }
            ExitCode::SUCCESS
        }
        SyncHookAction::ClaudePromptSubmit => {
            let input = match read_stdin(reader) {
                Ok(input) => input,
                Err(err) => {
                    let _ = writeln!(stderr, "hook error: failed to read stdin: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let dir = timing::default_register_timing_dir();
            let _ = claude::handle_prompt_submit_with_dir(&input, dir.as_deref(), now_unix_ms());
            ExitCode::SUCCESS
        }
        SyncHookAction::ClaudePreRegister => {
            let input = match read_stdin(reader) {
                Ok(input) => input,
                Err(err) => {
                    let _ = writeln!(stderr, "hook error: failed to read stdin: {err}");
                    return ExitCode::FAILURE;
                }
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
        SyncHookAction::ClaudePostRegister => {
            let input = match read_stdin(reader) {
                Ok(input) => input,
                Err(err) => {
                    let _ = writeln!(stderr, "hook error: failed to read stdin: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let env = claude::ClaudeHookEnv::from_env();
            if let Some(outcome) = claude::evaluate_post_register_outcome(&input, &env) {
                sync_mux_title_from_env(&outcome.registered_session_id);
                if let Some(json_out) = outcome.hook_output {
                    let _ = writeln!(stdout, "{json_out}");
                }
            }
            ExitCode::SUCCESS
        }
        SyncHookAction::ClaudePostWaitForMessage => {
            let input = match read_stdin(reader) {
                Ok(input) => input,
                Err(err) => {
                    let _ = writeln!(stderr, "hook error: failed to read stdin: {err}");
                    return ExitCode::FAILURE;
                }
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
            if let Some(json_out) =
                claude::evaluate_post_wait_for_message_with_style(&input, &display_fmt)
            {
                let _ = writeln!(stdout, "{json_out}");
            }
            ExitCode::SUCCESS
        }
        SyncHookAction::AntigravityPromptSubmit => {
            let input = match read_stdin(reader) {
                Ok(input) => input,
                Err(err) => {
                    let _ = writeln!(stderr, "hook error: failed to read stdin: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let dir = timing::default_register_timing_dir();
            let _ =
                antigravity::handle_prompt_submit_with_dir(&input, dir.as_deref(), now_unix_ms());
            let _ = writeln!(stdout, "{{}}");
            ExitCode::SUCCESS
        }
        SyncHookAction::AntigravityPostRegister => {
            let input = match read_stdin(reader) {
                Ok(input) => input,
                Err(err) => {
                    let _ = writeln!(stderr, "hook error: failed to read stdin: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let state_dir = antigravity::default_state_dir();
            let env_conv_id = read_non_empty_env("ANTIGRAVITY_CONVERSATION_ID");
            if let Some(outcome) = antigravity::evaluate_post_register_with_state(
                &input,
                state_dir.as_deref(),
                env_conv_id.as_deref(),
                now_unix_ms(),
            ) {
                sync_mux_title_from_env(&outcome.registered_session_id);
                let _ = writeln!(stdout, "{}", outcome.hook_output);
            } else {
                let _ = writeln!(stdout, "{{}}");
            }
            ExitCode::SUCCESS
        }
        SyncHookAction::CodexCheckSession {
            rollout,
            session_id,
        } => {
            let decision = codex::check_rollout_file(&rollout, &session_id);
            match decision {
                HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => ExitCode::SUCCESS,
                HookDecision::Deny { reason } => {
                    let _ = writeln!(stderr, "{reason}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn emit_hook_decision(decision: &HookDecision, stdout: &mut impl Write) -> ExitCode {
    if let Some(json_out) = decision.to_pre_tool_use_json() {
        let _ = writeln!(stdout, "{json_out}");
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "simulated stdin read failure",
            ))
        }
    }

    #[test]
    fn sync_hooks_report_stdin_read_errors_instead_of_discarding_them() {
        let actions = [
            SyncHookAction::ClaudeSessionStart,
            SyncHookAction::ClaudePromptSubmit,
            SyncHookAction::ClaudePreRegister,
            SyncHookAction::ClaudePostRegister,
            SyncHookAction::ClaudePostWaitForMessage,
            SyncHookAction::AntigravityPromptSubmit,
            SyncHookAction::AntigravityPostRegister,
        ];

        for action in actions {
            let mut reader = FailingReader;
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let code = run_sync_with_io(action, &mut reader, &mut stdout, &mut stderr);
            assert_eq!(code, ExitCode::FAILURE);
            assert!(stdout.is_empty());
            let err_text = String::from_utf8(stderr).unwrap();
            assert!(
                err_text.contains("hook error: failed to read stdin:"),
                "unexpected stderr: {err_text:?}"
            );
            assert!(
                err_text.contains("simulated stdin read failure"),
                "stderr missing root cause: {err_text:?}"
            );
        }
    }

    #[test]
    fn antigravity_prompt_submit_succeeds_with_empty_stdin_and_emits_empty_json() {
        let mut reader = std::io::Cursor::new(Vec::<u8>::new());
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_sync_with_io(
            SyncHookAction::AntigravityPromptSubmit,
            &mut reader,
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(code, ExitCode::SUCCESS);
        assert_eq!(String::from_utf8(stdout).unwrap(), "{}\n");
        assert!(stderr.is_empty());
    }
}
