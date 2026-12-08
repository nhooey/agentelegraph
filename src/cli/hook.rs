use std::io::Read;
use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, load_from_environment};
use agentelegraph::hooks::{HookDecision, antigravity, claude, codex, timing};
use agentelegraph::launch::sync_mux_title_from_env;
use agentelegraph::util::now_unix_ms;

use super::HookCommand;

pub async fn run(action: HookCommand) -> ExitCode {
    match action {
        HookCommand::ClaudeSessionStart => {
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_ok() {
                let env = claude::ClaudeHookEnv::from_env();
                if let Some(json_out) = claude::evaluate_session_start_with_env(&input, &env) {
                    println!("{json_out}");
                }
            }
            ExitCode::SUCCESS
        }
        HookCommand::ClaudePromptSubmit => {
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_ok() {
                let dir = timing::default_register_timing_dir();
                let _ =
                    claude::handle_prompt_submit_with_dir(&input, dir.as_deref(), now_unix_ms());
            }
            ExitCode::SUCCESS
        }
        HookCommand::ClaudePreRegister => {
            let mut input = String::new();
            if let Err(err) = std::io::stdin().read_to_string(&mut input) {
                eprintln!("hook error: {err}");
                return ExitCode::FAILURE;
            }
            let env = claude::ClaudeHookEnv::from_env();
            match claude::evaluate_pre_register_with_env(&input, &env) {
                Ok(decision) => emit_hook_decision(&decision),
                Err(err) => {
                    eprintln!("hook error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        HookCommand::ClaudePostRegister => {
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_ok() {
                let env = claude::ClaudeHookEnv::from_env();
                if let Some(outcome) = claude::evaluate_post_register_outcome(&input, &env) {
                    sync_mux_title_from_env(&outcome.registered_session_id);
                    if let Some(json_out) = outcome.hook_output {
                        println!("{json_out}");
                    }
                }
            }
            ExitCode::SUCCESS
        }
        HookCommand::ClaudePostWaitForMessage => {
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_ok() {
                let display_fmt = load_from_environment(None, &FlagOverrides::default())
                    .map(|effective| effective.config.display)
                    .unwrap_or_default();
                if let Some(json_out) =
                    claude::evaluate_post_wait_for_message_with_style(&input, &display_fmt)
                {
                    println!("{json_out}");
                }
            }
            ExitCode::SUCCESS
        }
        HookCommand::AntigravityPromptSubmit => {
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_ok() {
                let dir = timing::default_register_timing_dir();
                let _ = antigravity::handle_prompt_submit_with_dir(
                    &input,
                    dir.as_deref(),
                    now_unix_ms(),
                );
            }
            println!("{{}}");
            ExitCode::SUCCESS
        }
        HookCommand::AntigravityPreRegister => {
            let mut input = String::new();
            if let Err(err) = std::io::stdin().read_to_string(&mut input) {
                eprintln!("hook error: {err}");
                return ExitCode::FAILURE;
            }
            let env = antigravity::ConversationServiceEnv::from_env();
            match antigravity::evaluate_pre_register(&input, env.as_ref()).await {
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
        HookCommand::CodexCheckSession {
            rollout,
            session_id,
        } => {
            let decision = codex::check_rollout_file(&rollout, &session_id);
            match decision {
                HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => ExitCode::SUCCESS,
                HookDecision::Deny { reason } => {
                    eprintln!("{reason}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn emit_hook_decision(decision: &HookDecision) -> ExitCode {
    if let Some(json_out) = decision.to_pre_tool_use_json() {
        println!("{json_out}");
    }
    ExitCode::SUCCESS
}
