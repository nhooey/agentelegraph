//! Interactive mock MCP peer and endpoint probe for `agentelegraph-mux-e2e`.

mod protocol;
#[cfg(test)]
mod tests;
mod transport;

use std::io::{self, BufRead, Write};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli::{EXIT_FAIL, EXIT_OK, MockPeerArgs};

pub(crate) use protocol::{
    EXPECTED_MCP_TOOLS, InboundMessageDto, extract_tools_list, probe_mcp_endpoint,
    validate_tool_definitions,
};
use protocol::{
    ListSessionsToolResultDto, RegisterToolArgs, RegisterToolResultDto as RegResult,
    RevokeMessageToolArgs, RevokeMessageToolResultDto, SendMessageToolArgs,
    SendMessageToolResultDto, WaitForMessageToolArgs, WaitForMessageToolResultDto as WaitResult,
};
#[cfg(test)]
pub(crate) use protocol::{
    McpToolDefinitionDto, RegisterToolResultDto, ToolInputSchemaDto, WaitForMessageToolResultDto,
};
use transport::PeerTransport;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeerCommand {
    Noop,
    Quit,
    Ping,
    List,
    Wait {
        timeout_arg: String,
        tag: String,
    },
    BgWait {
        timeout_arg: String,
        tag: String,
    },
    Send {
        target: String,
        body: String,
    },
    SendSync {
        target: String,
        wait_reply_seconds: u64,
        body: String,
    },
    Revoke {
        arg: String,
    },
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopControl {
    Continue,
    Exit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MockPeerStateFile {
    session_id: String,
    session_secret: String,
}

pub(crate) fn parse_peer_command(raw_line: &str) -> PeerCommand {
    let stripped = raw_line.trim();
    if stripped.is_empty() {
        return PeerCommand::Noop;
    }
    let mut iter = stripped.splitn(3, char::is_whitespace);
    let verb = iter.next().unwrap_or("").to_ascii_lowercase();
    let rest1 = iter.next().map(str::trim_start);
    let rest2 = iter.next().map(str::trim_start);

    match verb.as_str() {
        "quit" | "exit" => PeerCommand::Quit,
        "ping" => PeerCommand::Ping,
        "list" => PeerCommand::List,
        "wait" => {
            let tokens: Vec<&str> = stripped.split_whitespace().collect();
            let timeout_arg = tokens.get(1).copied().unwrap_or("15").to_owned();
            let tag = tokens.get(2).copied().unwrap_or("").to_owned();
            PeerCommand::Wait { timeout_arg, tag }
        }
        "bg-wait" => {
            let tokens: Vec<&str> = stripped.split_whitespace().collect();
            let timeout_arg = tokens.get(1).copied().unwrap_or("30").to_owned();
            let tag = tokens.get(2).copied().unwrap_or("").to_owned();
            PeerCommand::BgWait { timeout_arg, tag }
        }
        "send" => match (rest1, rest2) {
            (Some(target), Some(body)) if !target.is_empty() && !body.is_empty() => {
                PeerCommand::Send {
                    target: target.to_owned(),
                    body: body.to_owned(),
                }
            }
            _ => PeerCommand::Error("usage: send <to_session> <body>".to_owned()),
        },
        "send-sync" => {
            let mut parts = stripped.splitn(4, char::is_whitespace);
            let _ = parts.next();
            let target = parts.next().map(str::trim);
            let wait_raw = parts.next().map(str::trim);
            let body = parts.next().map(str::trim_start);
            match (target, wait_raw, body) {
                (Some(t), Some(w), Some(b)) if !t.is_empty() && !b.is_empty() => {
                    match w.parse::<u64>() {
                        Ok(wait_reply_seconds) if wait_reply_seconds > 0 => PeerCommand::SendSync {
                            target: t.to_owned(),
                            wait_reply_seconds,
                            body: b.to_owned(),
                        },
                        _ => PeerCommand::Error(format!(
                            "invalid wait_reply_seconds for send-sync: {w}"
                        )),
                    }
                }
                _ => PeerCommand::Error(
                    "usage: send-sync <to_session> <wait_reply_seconds> <body>".to_owned(),
                ),
            }
        }
        "revoke" => {
            let tokens: Vec<&str> = stripped.split_whitespace().collect();
            match tokens.get(1) {
                Some(arg) => PeerCommand::Revoke {
                    arg: (*arg).to_owned(),
                },
                None => PeerCommand::Error("usage: revoke <message_id|last>".to_owned()),
            }
        }
        other => PeerCommand::Error(format!("unknown command: {other}")),
    }
}

pub(crate) fn resolve_revoke_message_id(arg: &str, last_sent_id: Option<i64>) -> Option<i64> {
    if arg.eq_ignore_ascii_case("last") {
        return last_sent_id;
    }
    arg.parse::<i64>().ok()
}

pub(crate) fn format_received_lines_with_prefix(
    prefix: &str,
    messages: &[InboundMessageDto],
) -> Vec<String> {
    messages
        .iter()
        .map(|msg| {
            let id = msg
                .id
                .map_or_else(|| "None".to_owned(), |id| id.to_string());
            let from = msg.from_session.as_deref().unwrap_or("None");
            let body = msg.body.as_deref().unwrap_or("");
            format!("[{prefix}] id={id} from={from} body={body}")
        })
        .collect()
}

fn emit_line(text: &str) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{text}");
    let _ = stdout.flush();
}

fn emit_wait_payload(prefix: &str, session_id: &str, payload: &WaitResult) {
    if payload.cancelled {
        emit_line(&format!("[{prefix}_CANCELLED] session_id={session_id}"));
        return;
    }
    if payload.broker_restarting {
        emit_line(&format!("[{prefix}_RESTARTING] session_id={session_id}"));
        return;
    }
    if payload.timed_out && payload.messages.is_empty() {
        emit_line(&format!("[{prefix}_TIMEOUT] session_id={session_id}"));
        return;
    }
    let recv_prefix = if prefix == "BG_WAIT" {
        "BG_RECV"
    } else {
        "RECV"
    };
    for line in format_received_lines_with_prefix(recv_prefix, &payload.messages) {
        emit_line(&line);
    }
    if let Some(rendered_text) = payload.rendered.as_deref()
        && payload.messages.iter().any(|m| m.body.is_none())
    {
        for line in rendered_text.lines() {
            emit_line(line);
        }
    }
}

struct PeerState {
    transport: PeerTransport,
    session_id: String,
    session_secret: String,
    last_sent_id: Option<i64>,
    bg_tasks: Vec<tokio::task::JoinHandle<()>>,
}

async fn handle_command(mut state: PeerState, cmd: PeerCommand) -> (PeerState, LoopControl) {
    match cmd {
        PeerCommand::Noop => (state, LoopControl::Continue),
        PeerCommand::Quit => {
            for handle in state.bg_tasks.drain(..) {
                handle.abort();
            }
            state.transport.shutdown().await;
            emit_line(&format!("[BYE] {}", state.session_id));
            (state, LoopControl::Exit)
        }
        PeerCommand::Ping => {
            emit_line("[PONG]");
            (state, LoopControl::Continue)
        }
        PeerCommand::Error(msg) => {
            emit_line(&format!("[ERR] {msg}"));
            (state, LoopControl::Continue)
        }
        PeerCommand::List => {
            let res: Result<ListSessionsToolResultDto, String> = state
                .transport
                .call_tool_typed("list_sessions", &json!({}), Some(Duration::from_secs(15)))
                .await;
            match res {
                Ok(payload) => {
                    let mut ids: Vec<String> = payload
                        .sessions
                        .into_iter()
                        .filter_map(|item| item.session_id)
                        .collect();
                    ids.sort();
                    emit_line(&format!(
                        "[SESSIONS] count={} ids={}",
                        ids.len(),
                        ids.join(",")
                    ));
                }
                Err(err) => emit_line(&format!("[ERR] list_sessions failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::Send { target, body } => {
            let args = SendMessageToolArgs {
                from_session: &state.session_id,
                session_secret: &state.session_secret,
                to_session: &target,
                body: &body,
                wait_reply_seconds: None,
            };
            let res: Result<SendMessageToolResultDto, String> = state
                .transport
                .call_tool_typed("send_message", &args, Some(Duration::from_secs(15)))
                .await;
            match res {
                Ok(payload) => {
                    let msg_id = payload.message.as_ref().and_then(|m| m.id);
                    let msg_state = payload
                        .message
                        .as_ref()
                        .and_then(|m| m.state.as_deref())
                        .unwrap_or("unknown");
                    let recipient_status = payload.recipient_status.as_deref().unwrap_or("unknown");
                    let id_str = msg_id.map_or_else(|| "None".to_owned(), |id| id.to_string());
                    emit_line(&format!(
                        "[SENT] id={id_str} to={target} state={msg_state} status={recipient_status}"
                    ));
                    state.last_sent_id = msg_id.or(state.last_sent_id);
                }
                Err(err) => emit_line(&format!("[ERR] send_message failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::SendSync {
            target,
            wait_reply_seconds,
            body,
        } => {
            let http_timeout = Duration::from_secs(wait_reply_seconds.saturating_add(15));
            let args = SendMessageToolArgs {
                from_session: &state.session_id,
                session_secret: &state.session_secret,
                to_session: &target,
                body: &body,
                wait_reply_seconds: Some(wait_reply_seconds),
            };
            let res: Result<SendMessageToolResultDto, String> = state
                .transport
                .call_tool_typed("send_message", &args, Some(http_timeout))
                .await;
            match res {
                Ok(payload) => {
                    let msg_id = payload.message.as_ref().and_then(|m| m.id);
                    state.last_sent_id = msg_id.or(state.last_sent_id);

                    if payload.reply_timed_out {
                        emit_line(&format!("[SYNC_TIMEOUT] to={target}"));
                        return (state, LoopControl::Continue);
                    }
                    if let Some(reply) = payload.reply {
                        let reply_id = reply
                            .id
                            .map_or_else(|| "None".to_owned(), |id| id.to_string());
                        let reply_from = reply.from_session.as_deref().unwrap_or("None");
                        let reply_body = reply.body.as_deref().unwrap_or("");
                        emit_line(&format!(
                            "[SYNC_REPLY] id={reply_id} from={reply_from} body={reply_body}"
                        ));
                        if reply.body.is_none()
                            && let Some(rendered) = payload.rendered.as_deref()
                        {
                            for line in rendered.lines() {
                                emit_line(line);
                            }
                        }
                    } else {
                        emit_line("[ERR] send-sync returned without reply or timeout");
                    }
                }
                Err(err) => emit_line(&format!("[ERR] send-sync failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::Revoke { arg } => {
            let Some(resolved_id) = resolve_revoke_message_id(&arg, state.last_sent_id) else {
                emit_line(&format!("[ERR] invalid message id for revoke: {arg}"));
                return (state, LoopControl::Continue);
            };
            let args = RevokeMessageToolArgs {
                from_session: &state.session_id,
                session_secret: &state.session_secret,
                message_id: resolved_id,
            };
            let res: Result<RevokeMessageToolResultDto, String> = state
                .transport
                .call_tool_typed("revoke_message", &args, Some(Duration::from_secs(15)))
                .await;
            match res {
                Ok(payload) => {
                    let msg_state = payload
                        .message
                        .as_ref()
                        .and_then(|m| m.state.as_deref())
                        .unwrap_or("unknown");
                    emit_line(&format!("[REVOKED] id={resolved_id} state={msg_state}"));
                }
                Err(err) => emit_line(&format!("[ERR] revoke_message failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::Wait { timeout_arg, tag } => {
            let Ok(wait_seconds) = timeout_arg.parse::<i64>() else {
                emit_line(&format!("[ERR] invalid wait timeout: {timeout_arg}"));
                return (state, LoopControl::Continue);
            };
            let tag_suffix = if tag.is_empty() {
                String::new()
            } else {
                format!(" tag={tag}")
            };
            emit_line(&format!(
                "[WAIT_BEGIN] session_id={} timeout={wait_seconds}{tag_suffix}",
                state.session_id
            ));
            let http_timeout = if wait_seconds < 0 {
                Duration::from_secs(3600)
            } else {
                Duration::from_secs(u64::try_from(wait_seconds).unwrap_or(0) + 15)
            };
            let args = WaitForMessageToolArgs {
                session_id: &state.session_id,
                session_secret: &state.session_secret,
                timeout_seconds: wait_seconds,
            };
            let res: Result<WaitResult, String> = state
                .transport
                .call_tool_typed("wait_for_message", &args, Some(http_timeout))
                .await;
            match res {
                Ok(payload) => emit_wait_payload("WAIT", &state.session_id, &payload),
                Err(err) => emit_line(&format!("[ERR] wait_for_message failed: {err}")),
            }
            (state, LoopControl::Continue)
        }
        PeerCommand::BgWait { timeout_arg, tag } => {
            let Ok(wait_seconds) = timeout_arg.parse::<i64>() else {
                emit_line(&format!("[ERR] invalid bg-wait timeout: {timeout_arg}"));
                return (state, LoopControl::Continue);
            };
            let tag_suffix = if tag.is_empty() {
                String::new()
            } else {
                format!(" tag={tag}")
            };
            emit_line(&format!(
                "[BG_WAIT_BEGIN] session_id={} timeout={wait_seconds}{tag_suffix}",
                state.session_id
            ));
            let http_timeout = if wait_seconds < 0 {
                Duration::from_secs(3600)
            } else {
                Duration::from_secs(u64::try_from(wait_seconds).unwrap_or(0) + 15)
            };
            let transport = state.transport.clone();
            let session_id = state.session_id.clone();
            let session_secret = state.session_secret.clone();
            let handle = tokio::spawn(async move {
                let args = WaitForMessageToolArgs {
                    session_id: &session_id,
                    session_secret: &session_secret,
                    timeout_seconds: wait_seconds,
                };
                let res: Result<WaitResult, String> = transport
                    .call_tool_typed("wait_for_message", &args, Some(http_timeout))
                    .await;
                match res {
                    Ok(payload) => emit_wait_payload("BG_WAIT", &session_id, &payload),
                    Err(err) => emit_line(&format!("[BG_ERR] wait_for_message failed: {err}")),
                }
            });
            state.bg_tasks.push(handle);
            (state, LoopControl::Continue)
        }
    }
}

fn load_state_file(path: &Path) -> Result<MockPeerStateFile, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|err| format!("read mock state {}: {err}", path.display()))?;
    serde_json::from_str(&raw).map_err(|err| format!("parse mock state {}: {err}", path.display()))
}

fn save_state_file(path: &Path, state: &MockPeerStateFile) -> Result<(), String> {
    let serialized = serde_json::to_string_pretty(state).map_err(|err| err.to_string())?;
    let payload = format!("{serialized}\n");
    agentelegraph::util::fs::write_owner_only_atomic(path, payload.as_bytes())
        .map_err(|err| format!("write mock state {}: {err}", path.display()))
}

pub(crate) async fn run_interactive_peer(args: MockPeerArgs) -> u8 {
    if let Ok(pid_path) = std::env::var("AGENTELEGRAPH_E2E_PID_FILE") {
        let trimmed = pid_path.trim();
        if !trimmed.is_empty() {
            let pid_payload = format!("{}\n", std::process::id());
            let _ =
                agentelegraph::util::fs::write_atomic(Path::new(trimmed), pid_payload.as_bytes());
        }
    }

    let (resolved_session_id, cached_secret) = if args.resume {
        let Some(state_path) = args.state_file.as_deref() else {
            emit_line("[FATAL] --resume requires --state-file");
            return EXIT_FAIL;
        };
        match load_state_file(state_path) {
            Ok(saved) => (saved.session_id, Some(saved.session_secret)),
            Err(err) => {
                emit_line(&format!("[FATAL] resume load failed: {err}"));
                return EXIT_FAIL;
            }
        }
    } else {
        match args.session_id.clone() {
            Some(sid) if !sid.trim().is_empty() => (sid, None),
            _ => {
                emit_line("[FATAL] --session-id is required unless --resume is set");
                return EXIT_FAIL;
            }
        }
    };

    emit_line(&format!(
        "[BANNER] agentelegraph-e2e={} role={} session_id={} mcp_url={} transport={}",
        args.run_id,
        args.role,
        resolved_session_id,
        args.mcp_url,
        args.transport.as_str()
    ));

    let client_name = format!("agentelegraph-e2e-{}-{}", args.run_id, args.role);
    let transport = match PeerTransport::connect(&args, &client_name).await {
        Ok(t) => t,
        Err(err) => {
            emit_line(&format!("[FATAL] MCP initialize failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let tools_res = transport.list_tools().await.and_then(extract_tools_list);
    let tools = match tools_res {
        Ok(t) => t,
        Err(err) => {
            emit_line(&format!("[FATAL] tools/list failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let validation = validate_tool_definitions(&tools);
    if !validation.ok {
        emit_line(&format!(
            "[FATAL] tool schema verification failed: {}",
            validation.error.unwrap_or_default()
        ));
        return EXIT_FAIL;
    }
    emit_line(&format!("[TOOLS] {}", validation.present.join(",")));

    let reg_args = RegisterToolArgs {
        session_id: &resolved_session_id,
        vendor: &args.vendor,
        workspace: &args.workspace,
        mode: "listen",
        description: format!("agentelegraph-e2e {} {}", args.run_id, args.role),
        session_secret: cached_secret.as_deref(),
    };
    let reg_payload: RegResult = match transport
        .call_tool_typed("register", &reg_args, Some(Duration::from_secs(15)))
        .await
    {
        Ok(dto) => dto,
        Err(err) => {
            emit_line(&format!("[FATAL] register failed: {err}"));
            return EXIT_FAIL;
        }
    };

    let session_secret = reg_payload.session_secret.unwrap_or_default();
    if session_secret.is_empty() {
        emit_line("[FATAL] register did not return session_secret");
        return EXIT_FAIL;
    }

    if let Some(state_path) = args.state_file.as_deref()
        && let Err(err) = save_state_file(
            state_path,
            &MockPeerStateFile {
                session_id: resolved_session_id.clone(),
                session_secret: session_secret.clone(),
            },
        )
    {
        emit_line(&format!("[FATAL] save state failed: {err}"));
        return EXIT_FAIL;
    }

    let mut peer_ids: Vec<String> = reg_payload
        .active_peers
        .into_iter()
        .filter_map(|p| p.session_id)
        .collect();
    peer_ids.sort();
    let created = reg_payload.created;

    if args.resume {
        emit_line(&format!(
            "[RESUMED] session_id={} created={created} peers={}",
            resolved_session_id,
            peer_ids.join(",")
        ));
    } else {
        emit_line(&format!(
            "[REGISTERED] session_id={} created={created} peers={}",
            resolved_session_id,
            peer_ids.join(",")
        ));
    }
    emit_line(&format!("[READY] {}", resolved_session_id));

    let mut state = PeerState {
        transport,
        session_id: resolved_session_id,
        session_secret,
        last_sent_id: None,
        bg_tasks: Vec::new(),
    };

    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = stdin.lock();
        loop {
            let mut buf = String::new();
            match reader.read_line(&mut buf) {
                Ok(0) => {
                    let _ = line_tx.send(None);
                    break;
                }
                Ok(_) => {
                    if line_tx.send(Some(buf)).is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = line_tx.send(None);
                    break;
                }
            }
        }
    });

    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    loop {
        {
            let mut stdout = io::stdout().lock();
            let _ = write!(stdout, "agentelegraph-peer> ");
            let _ = stdout.flush();
        }

        let next_line = tokio::select! {
            item = line_rx.recv() => item.flatten(),
            _ = tokio::signal::ctrl_c() => {
                state.transport.shutdown().await;
                emit_line("[SIGNAL] shutting down");
                return EXIT_OK;
            }
            _ = async {
                #[cfg(unix)]
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => {
                state.transport.shutdown().await;
                emit_line("[SIGNAL] shutting down");
                return EXIT_OK;
            }
        };

        let Some(raw_line) = next_line else {
            state.transport.shutdown().await;
            emit_line(&format!("[EOF] {}", state.session_id));
            return EXIT_OK;
        };

        let cmd = parse_peer_command(&raw_line);
        let (next_state, control) = handle_command(state, cmd).await;
        state = next_state;
        match control {
            LoopControl::Continue => {}
            LoopControl::Exit => return EXIT_OK,
        }
    }
}
