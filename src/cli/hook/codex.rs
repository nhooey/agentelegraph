//! Codex CLI hook subcommand entrypoints.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use agentelegraph::hooks::{HookDecision, codex};

pub(super) fn run_check_session(
    rollout: &Path,
    session_id: &str,
    stderr: &mut impl Write,
) -> ExitCode {
    let decision = codex::check_rollout_file(rollout, session_id);
    match decision {
        HookDecision::Allow | HookDecision::AllowWithUpdatedInput(_) => ExitCode::SUCCESS,
        HookDecision::Deny { reason } => {
            let _ = writeln!(stderr, "{reason}");
            ExitCode::FAILURE
        }
    }
}
