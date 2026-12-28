//! Zero-LLM `agentelegraph revoke` CLI fast-path over `POST /messages/revoke`.

use std::path::Path;
use std::process::ExitCode;

use agentelegraph::config::FlagOverrides;
use agentelegraph::core::format_revoke_with_remote_style;
use agentelegraph::protocol::http::RevokeMessageParams;

use super::credentials::{detect_cli_render_target, resolve_credentials_from_env};
use super::{BrokerCliContext, emit_broker_envelope, open_broker_client, report_client_error};

pub async fn run(
    config_path: Option<&Path>,
    flags: &FlagOverrides,
    message_id: i64,
    from: Option<&str>,
    secret: Option<&str>,
    json_output: bool,
) -> ExitCode {
    let BrokerCliContext { effective, client } = match open_broker_client(config_path, flags) {
        Ok(ctx) => ctx,
        Err(code) => return code,
    };

    let creds = resolve_credentials_from_env(from, secret);
    let params = RevokeMessageParams {
        message_id,
        from_session: creds.session_id,
        session_secret: creds.session_secret,
    };

    let resp = match client.revoke_message(&params).await {
        Ok(resp) => resp,
        Err(err) => return report_client_error(&err),
    };

    emit_broker_envelope(
        &resp,
        "revoke",
        json_output,
        &effective.config.display,
        None,
        |payload| {
            let target = detect_cli_render_target();
            format_revoke_with_remote_style(
                payload.message.to_session.as_str(),
                payload.message.id.as_i64(),
                payload.remote_revoke_queued,
                &effective.config.display,
                target,
            )
        },
    )
}
