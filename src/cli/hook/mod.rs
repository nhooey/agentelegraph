//! Top-level CLI hook subcommand dispatcher.

mod antigravity;
mod claude;
mod codex;
mod stdin;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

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
        HookCommand::AntigravitySessionStart => antigravity::run_session_start().await,
        HookCommand::AntigravityPreRegister => antigravity::run_pre_register().await,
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
        SyncHookAction::ClaudeSessionStart => claude::run_session_start(reader, stdout, stderr),
        SyncHookAction::ClaudePromptSubmit => claude::run_prompt_submit(reader, stderr),
        SyncHookAction::ClaudePreRegister => claude::run_pre_register(reader, stdout, stderr),
        SyncHookAction::ClaudePostRegister => claude::run_post_register(reader, stdout, stderr),
        SyncHookAction::ClaudePostWaitForMessage => {
            claude::run_post_wait_for_message(reader, stdout, stderr)
        }
        SyncHookAction::AntigravityPromptSubmit => {
            antigravity::run_prompt_submit(reader, stdout, stderr)
        }
        SyncHookAction::AntigravityPostRegister => {
            antigravity::run_post_register(reader, stdout, stderr)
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
