//! Top-level CLI hook subcommand dispatcher.

mod antigravity;
mod claude;
mod codex;
mod stdin;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use agentelegraph::launch::{ENV_DISABLE, is_disable_env_value};

use crate::cli::HookCommand;

/// Returns `true` when `AGENTELEGRAPH_DISABLE` is set to a truthy value (`1`, `true`, `yes`, `on`),
/// instructing hook entrypoints to short-circuit cleanly without contacting the broker or mutating state.
pub(super) fn is_hooks_disabled_from_env() -> bool {
    std::env::var(ENV_DISABLE)
        .ok()
        .as_deref()
        .is_some_and(is_disable_env_value)
}

enum SyncHookAction {
    ClaudePreRegister,
    ClaudePostRegister,
    ClaudePostWaitForMessage,
    AntigravityPostRegister,
    AntigravityPostInvocation,
    CodexCheckSession {
        rollout: PathBuf,
        session_id: String,
    },
}

pub async fn run(action: HookCommand) -> ExitCode {
    match action {
        HookCommand::AntigravitySessionStart => antigravity::run_session_start().await,
        HookCommand::AntigravityPreRegister => antigravity::run_pre_register().await,
        HookCommand::AntigravityPostRegister => {
            run_sync(SyncHookAction::AntigravityPostRegister).await
        }
        HookCommand::AntigravityPostInvocation => {
            run_sync(SyncHookAction::AntigravityPostInvocation).await
        }
        HookCommand::AntigravityStop => antigravity::run_stop().await,
        HookCommand::ClaudeSessionStart => claude::run_session_start().await,
        HookCommand::ClaudePromptSubmit => claude::run_prompt_submit().await,
        HookCommand::ClaudePreRegister => run_sync(SyncHookAction::ClaudePreRegister).await,
        HookCommand::ClaudePostRegister => run_sync(SyncHookAction::ClaudePostRegister).await,
        HookCommand::ClaudePostWaitForMessage => {
            run_sync(SyncHookAction::ClaudePostWaitForMessage).await
        }
        HookCommand::AntigravityPromptSubmit => antigravity::run_prompt_submit().await,
        HookCommand::CodexCheckSession {
            rollout,
            session_id,
        } => {
            run_sync(SyncHookAction::CodexCheckSession {
                rollout,
                session_id,
            })
            .await
        }
    }
}

async fn run_sync(action: SyncHookAction) -> ExitCode {
    tokio::task::spawn_blocking(move || {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let stderr = std::io::stderr();
        let mut reader = stdin.lock();
        let mut out = stdout.lock();
        let mut err = stderr.lock();
        run_sync_with_io(action, &mut reader, &mut out, &mut err)
    })
    .await
    .unwrap_or(ExitCode::FAILURE)
}

fn run_sync_with_io(
    action: SyncHookAction,
    reader: &mut impl Read,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    match action {
        SyncHookAction::ClaudePreRegister => claude::run_pre_register(reader, stdout, stderr),
        SyncHookAction::ClaudePostRegister => claude::run_post_register(reader, stdout, stderr),
        SyncHookAction::ClaudePostWaitForMessage => {
            claude::run_post_wait_for_message(reader, stdout, stderr)
        }
        SyncHookAction::AntigravityPostRegister => {
            antigravity::run_post_register(reader, stdout, stderr)
        }
        SyncHookAction::AntigravityPostInvocation => {
            antigravity::run_post_invocation(reader, stdout, stderr)
        }
        SyncHookAction::CodexCheckSession {
            rollout,
            session_id,
        } => codex::run_check_session(&rollout, &session_id, stderr),
    }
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
            SyncHookAction::ClaudePreRegister,
            SyncHookAction::ClaudePostRegister,
            SyncHookAction::ClaudePostWaitForMessage,
            SyncHookAction::AntigravityPostRegister,
            SyncHookAction::AntigravityPostInvocation,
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

    #[tokio::test]
    async fn antigravity_prompt_submit_succeeds_with_empty_stdin_and_emits_empty_json() {
        let env = agentelegraph::hooks::antigravity::AntigravityPromptSubmitEnv::default();
        let outcome = agentelegraph::hooks::antigravity::handle_prompt_submit("", &env).await;
        assert_eq!(outcome.hook_output, serde_json::json!({}));
        assert_eq!(outcome.mux_title, None);
    }
}
