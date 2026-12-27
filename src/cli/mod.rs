//! Command-line argument definitions and subcommand dispatch.

mod args;
mod broker;
mod config;
mod daemon;
mod harness;
#[cfg(test)]
mod tests;

use std::process::ExitCode;

use agentelegraph::config::{FlagOverrides, PromptNamePolicy};
use agentelegraph::core::{
    AckState, DeliveryState, QuerySort, QueryView, RecipientStatus, RegisterMode, SummaryGroupBy,
};
use agentelegraph::setup::SetupClient;

pub use self::args::{
    BrokerEndpointArgs, BrokerUrlArgs, Cli, Command, ConfigCommand, HookCommand,
    MessagesCommandArgs, PreviewFormatArg, QueryCommandArgs, SendCommandArgs, ServeOverrides,
    UnreadCommandArgs,
};

/// Validates that top-level `ServeOverrides` flags were not supplied alongside a subcommand.
pub fn validate_top_level_overrides(cli: &Cli) -> Result<(), String> {
    if cli.command.is_none() {
        return Ok(());
    }
    let flags = cli.serve.provided_flags();
    if flags.is_empty() {
        return Ok(());
    }
    Err(format!(
        "top-level serve option(s) {} cannot be used before a subcommand; pass subcommand options after the subcommand name",
        flags.join(", ")
    ))
}

/// Dispatches the parsed CLI invocation and returns the process exit code.
pub async fn run(cli: Cli) -> ExitCode {
    if let Err(err) = validate_top_level_overrides(&cli) {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }

    match cli.command {
        Some(Command::Config { action }) => config::manage::run(action),
        Some(Command::Hook { action }) => harness::hook::run(action).await,
        Some(Command::Setup {
            broker,
            dry_run,
            clients,
            service,
            direct_http,
        }) => {
            let setup_clients =
                clients.map(|items| items.into_iter().map(SetupClient::from).collect::<Vec<_>>());
            config::setup::run(&broker, dry_run, setup_clients, service, direct_http)
        }
        Some(Command::Launch {
            harness,
            broker,
            bin,
            name,
            mode,
            prompt_name,
            no_prompt_name,
            no_agentelegraph,
            check_broker,
            healthz_timeout_ms,
            dry_run,
            extra_args,
        }) => {
            let prompt_name_override = if prompt_name {
                Some(PromptNamePolicy::Always)
            } else if no_prompt_name {
                Some(PromptNamePolicy::Never)
            } else {
                None
            };
            harness::launch::run(harness::launch::LaunchRequest {
                harness: harness.into(),
                broker: &broker,
                bin: bin.as_deref(),
                name: name.as_deref(),
                mode: mode.map(RegisterMode::from),
                prompt_name_override,
                no_agentelegraph,
                check_broker,
                healthz_timeout_ms,
                dry_run,
                extra_args: &extra_args,
            })
            .await
        }
        Some(Command::McpProxy {
            broker,
            reconnect_timeout_seconds,
        }) => daemon::mcp_proxy::run(&broker, reconnect_timeout_seconds).await,
        Some(Command::Preview {
            system_config,
            config,
            format,
        }) => config::preview::run(system_config.as_deref(), config.as_deref(), format),
        Some(Command::SessionTitle { set, ensure, json }) => {
            harness::session_title::run(set.as_deref(), ensure.as_deref(), json).await
        }
        Some(Command::PushBridge {
            harness,
            broker,
            state_dir,
            poll_interval_ms,
            agentapi_timeout_ms,
            once,
        }) => {
            let flags = FlagOverrides::from(&broker);
            daemon::push_bridge::run(
                harness.into(),
                broker.config.as_deref(),
                &flags,
                state_dir,
                poll_interval_ms,
                agentapi_timeout_ms,
                once,
            )
            .await
        }
        Some(Command::Status {
            broker,
            message,
            from,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            let args = broker::status::StatusCliArgs {
                message_id: message,
                from,
                secret,
                json,
            };
            broker::status::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Activity {
            broker,
            window_seconds,
            waiting_only,
            limit,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            let args = broker::activity::ActivityCliArgs {
                window_seconds,
                waiting_only,
                limit,
                json,
            };
            broker::activity::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Query(query_cmd)) => {
            let QueryCommandArgs {
                broker,
                view,
                from,
                session,
                conversation_id,
                vendor,
                workspace,
                mode,
                state,
                last_seen_within,
                exclude_self,
                exclude_sessions,
                group_by,
                verbose,
                filter,
                auth,
            } = *query_cmd;
            let flags = FlagOverrides::from(&broker);
            let mut args = filter.into_query_cli_args(
                view.into(),
                from,
                state.into_iter().map(DeliveryState::from).collect(),
                auth,
            );
            args.session = session;
            args.conversation_id = conversation_id;
            args.vendor = vendor;
            args.workspace = workspace;
            args.mode = mode.into_iter().map(RegisterMode::from).collect();
            args.last_seen_within = last_seen_within;
            args.exclude_self = exclude_self;
            args.exclude_sessions = exclude_sessions;
            args.group_by = group_by.map(SummaryGroupBy::from);
            args.verbose = verbose;
            broker::query::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Unread(unread_cmd)) => {
            let UnreadCommandArgs {
                broker,
                from,
                include_body,
                filter,
                auth,
            } = *unread_cmd;
            let flags = FlagOverrides::from(&broker);
            let mut args = filter.into_query_cli_args(
                QueryView::Messages,
                from,
                vec![DeliveryState::Pending],
                auth,
            );
            args.no_body = !include_body;
            broker::query::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Send(send_cmd)) => {
            let SendCommandArgs {
                broker,
                to_session,
                body_positional,
                body_flag,
                stdin,
                to_filter_json,
                filter_session_id,
                filter_conversation_id,
                filter_vendor,
                filter_workspace,
                filter_mode,
                filter_status,
                exclude_sessions,
                include_self,
                max_recipients,
                min_recipients,
                thread,
                idempotency_key,
                require_ack,
                ack_timeout_seconds,
                notify_if_unread_after_seconds,
                wait_reply,
                from,
                secret,
                dry_run,
                json,
            } = *send_cmd;
            let flags = FlagOverrides::from(&broker);
            let args = broker::send::SendCliArgs {
                to_session,
                body_positional,
                body_flag,
                stdin,
                to_filter_json,
                filter_session_id,
                filter_conversation_id,
                filter_vendor,
                filter_workspace,
                filter_mode: filter_mode.into_iter().map(RegisterMode::from).collect(),
                filter_status: filter_status
                    .into_iter()
                    .map(RecipientStatus::from)
                    .collect(),
                exclude_sessions,
                include_self,
                max_recipients,
                min_recipients,
                thread,
                idempotency_key,
                require_ack,
                ack_timeout_seconds,
                notify_if_unread_after_seconds,
                wait_reply,
                from,
                secret,
                dry_run,
                json,
            };
            broker::send::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Wait {
            broker,
            session,
            timeout,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            broker::wait::run(
                broker.config.as_deref(),
                &flags,
                session.as_deref(),
                timeout,
                secret.as_deref(),
                json,
            )
            .await
        }
        Some(Command::Revoke {
            broker,
            message_id,
            from,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            broker::revoke::run(
                broker.config.as_deref(),
                &flags,
                message_id,
                from.as_deref(),
                secret.as_deref(),
                json,
            )
            .await
        }
        Some(Command::Ack {
            broker,
            message_id,
            status,
            note,
            from,
            secret,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            let args = broker::ack::AckCliArgs {
                message_id,
                status: status.into(),
                note,
                from,
                secret,
                json,
            };
            broker::ack::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::Messages(msg_cmd)) => {
            let MessagesCommandArgs {
                broker,
                peer,
                since_id,
                from,
                state,
                filter,
                session_id,
                secret,
                json,
            } = *msg_cmd;
            let flags = FlagOverrides::from(&broker);
            let args = broker::messages::MessagesCliArgs {
                peer,
                thread: filter.thread,
                since_id,
                limit: filter.limit,
                from,
                session_id,
                secret,
                to: filter.to,
                state: state.into_iter().map(DeliveryState::from).collect(),
                status: filter
                    .status
                    .into_iter()
                    .map(RecipientStatus::from)
                    .collect(),
                sender_status: filter
                    .sender_status
                    .into_iter()
                    .map(RecipientStatus::from)
                    .collect(),
                ack_state: filter.ack_state.into_iter().map(AckState::from).collect(),
                ack_expired: filter.ack_expired,
                min_age: filter.min_age,
                max_age: filter.max_age,
                created_after: filter.created_after,
                created_before: filter.created_before,
                sort: filter.sort.map(QuerySort::from),
                no_body: filter.no_body,
                json,
            };
            broker::messages::run(broker.config.as_deref(), &flags, &args).await
        }
        Some(Command::CancelWaiter {
            broker,
            session_id,
            all,
            secret,
            admin_token,
            json,
        }) => {
            let flags = FlagOverrides::from(&broker);
            broker::cancel_waiter::run(
                broker.config.as_deref(),
                &flags,
                session_id.as_deref(),
                all,
                secret.as_deref(),
                admin_token.as_deref(),
                json,
            )
            .await
        }
        Some(Command::Serve { overrides }) => daemon::serve::run(&overrides).await,
        None => daemon::serve::run(&cli.serve).await,
    }
}
