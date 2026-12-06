#!/usr/bin/env python3
"""Interactive PTY mock MCP peer for agentelegraph-mux-e2e (--scenario mock)."""

from __future__ import annotations

import argparse
from dataclasses import dataclass, replace
import os
from pathlib import Path
import signal
import sys
from typing import Any, Mapping, Optional, Tuple

LIB_DIR = Path(__file__).resolve().parent
if str(LIB_DIR) not in sys.path:
    sys.path = [str(LIB_DIR), *sys.path]

from mcp_client import (  # noqa: E402
    McpConnection,
    build_no_proxy_opener,
    call_mcp_tool,
    connect_mcp,
    list_mcp_tools,
    validate_tool_definitions,
)


@dataclass(frozen=True)
class PeerConfig:
    """Immutable configuration for an interactive mock MCP peer."""

    run_id: str
    role: str
    session_id: str
    vendor: str
    workspace: str
    mcp_url: str


@dataclass(frozen=True)
class PeerState:
    """Immutable session state updated across REPL turns."""

    conn: McpConnection
    session_id: str
    session_secret: str
    last_sent_id: Optional[int]


@dataclass(frozen=True)
class PeerCommand:
    """Parsed interactive PTY peer command."""

    kind: str
    target: str = ""
    argument: str = ""
    raw: str = ""


def parse_peer_command(raw_line: str) -> PeerCommand:
    """Parse one interactive PTY command line into a PeerCommand value."""
    stripped = raw_line.strip()
    if not stripped:
        return PeerCommand(kind="noop", raw=raw_line)
    parts = stripped.split(None, 2)
    verb = parts[0].lower()
    if verb in {"quit", "exit"}:
        return PeerCommand(kind="quit", raw=stripped)
    if verb == "ping":
        return PeerCommand(kind="ping", raw=stripped)
    if verb == "list":
        return PeerCommand(kind="list", raw=stripped)
    if verb == "wait":
        timeout_arg = parts[1] if len(parts) >= 2 else "15"
        tag_arg = parts[2] if len(parts) >= 3 else ""
        return PeerCommand(kind="wait", target=tag_arg, argument=timeout_arg, raw=stripped)
    if verb == "send":
        if len(parts) < 3:
            return PeerCommand(
                kind="error",
                argument="usage: send <to_session> <body>",
                raw=stripped,
            )
        return PeerCommand(
            kind="send",
            target=parts[1],
            argument=parts[2],
            raw=stripped,
        )
    if verb == "revoke":
        if len(parts) < 2:
            return PeerCommand(
                kind="error",
                argument="usage: revoke <message_id|last>",
                raw=stripped,
            )
        return PeerCommand(kind="revoke", argument=parts[1], raw=stripped)
    return PeerCommand(
        kind="error",
        argument=f"unknown command: {verb}",
        raw=stripped,
    )


def resolve_revoke_message_id(
    arg: str,
    last_sent_id: Optional[int],
) -> Optional[int]:
    """Resolve a `revoke` command argument ('last' or numeric ID) into an integer message ID."""
    if arg.lower() == "last":
        return last_sent_id
    try:
        return int(arg)
    except ValueError:
        return None


def format_received_lines(messages: tuple[Mapping[str, Any], ...]) -> tuple[str, ...]:
    """Format inbound message records for PTY output assertions."""
    return tuple(
        f"[RECV] id={msg.get('id')} from={msg.get('from_session')} body={msg.get('body')}"
        for msg in messages
    )


def emit_line(text: str) -> None:
    """Write a line to stdout and flush immediately for PTY screen capture."""
    sys.stdout.write(f"{text}\n")
    sys.stdout.flush()


def handle_command(
    opener: Any,
    state: PeerState,
    cmd: PeerCommand,
) -> Tuple[PeerState, bool]:
    """Execute one parsed command against MCP and return (next_state, should_quit)."""
    if cmd.kind == "noop":
        return state, False
    if cmd.kind == "quit":
        emit_line(f"[BYE] {state.session_id}")
        return state, True
    if cmd.kind == "ping":
        emit_line("[PONG]")
        return state, False
    if cmd.kind == "error":
        emit_line(f"[ERR] {cmd.argument}")
        return state, False

    if cmd.kind == "list":
        next_conn, ok, payload, err = call_mcp_tool(
            opener,
            state.conn,
            "list_sessions",
            {},
            timeout_seconds=15.0,
        )
        next_state = replace(state, conn=next_conn)
        if not ok or not isinstance(payload, Mapping):
            emit_line(f"[ERR] list_sessions failed: {err}")
            return next_state, False
        raw_sessions = payload.get("sessions")
        ids = (
            tuple(
                sorted(
                    str(item.get("session_id", ""))
                    for item in raw_sessions
                    if isinstance(item, Mapping)
                )
            )
            if isinstance(raw_sessions, list)
            else ()
        )
        emit_line(f"[SESSIONS] count={len(ids)} ids={','.join(ids)}")
        return next_state, False

    if cmd.kind == "send":
        next_conn, ok, payload, err = call_mcp_tool(
            opener,
            state.conn,
            "send_message",
            {
                "from_session": state.session_id,
                "to_session": cmd.target,
                "body": cmd.argument,
            },
            timeout_seconds=15.0,
        )
        if not ok or not isinstance(payload, Mapping):
            emit_line(f"[ERR] send_message failed: {err}")
            return replace(state, conn=next_conn), False
        msg = payload.get("message")
        msg_id = msg.get("id") if isinstance(msg, Mapping) else None
        msg_state = msg.get("state") if isinstance(msg, Mapping) else "unknown"
        recipient_status = payload.get("recipient_status", "unknown")
        emit_line(
            f"[SENT] id={msg_id} to={cmd.target} state={msg_state} status={recipient_status}"
        )
        next_last_id = int(msg_id) if isinstance(msg_id, int) else state.last_sent_id
        return replace(state, conn=next_conn, last_sent_id=next_last_id), False

    if cmd.kind == "revoke":
        resolved_id = resolve_revoke_message_id(cmd.argument, state.last_sent_id)
        if resolved_id is None:
            emit_line(f"[ERR] invalid message id for revoke: {cmd.argument}")
            return state, False
        next_conn, ok, payload, err = call_mcp_tool(
            opener,
            state.conn,
            "revoke_message",
            {
                "from_session": state.session_id,
                "message_id": resolved_id,
            },
            timeout_seconds=15.0,
        )
        next_state = replace(state, conn=next_conn)
        if not ok or not isinstance(payload, Mapping):
            emit_line(f"[ERR] revoke_message failed: {err}")
            return next_state, False
        msg = payload.get("message")
        msg_state = msg.get("state") if isinstance(msg, Mapping) else "unknown"
        emit_line(f"[REVOKED] id={resolved_id} state={msg_state}")
        return next_state, False

    if cmd.kind == "wait":
        try:
            wait_seconds = int(cmd.argument)
        except ValueError:
            emit_line(f"[ERR] invalid wait timeout: {cmd.argument}")
            return state, False
        tag_suffix = f" tag={cmd.target}" if cmd.target else ""
        emit_line(f"[WAIT_BEGIN] session_id={state.session_id} timeout={wait_seconds}{tag_suffix}")
        http_timeout = 3600.0 if wait_seconds < 0 else float(wait_seconds) + 15.0
        next_conn, ok, payload, err = call_mcp_tool(
            opener,
            state.conn,
            "wait_for_message",
            {
                "session_id": state.session_id,
                "session_secret": state.session_secret,
                "timeout_seconds": wait_seconds,
            },
            timeout_seconds=http_timeout,
        )
        next_state = replace(state, conn=next_conn)
        if not ok or not isinstance(payload, Mapping):
            emit_line(f"[ERR] wait_for_message failed: {err}")
            return next_state, False
        if payload.get("cancelled") is True:
            emit_line(f"[WAIT_CANCELLED] session_id={state.session_id}")
            return next_state, False
        raw_messages = payload.get("messages")
        messages = (
            tuple(m for m in raw_messages if isinstance(m, Mapping))
            if isinstance(raw_messages, list)
            else ()
        )
        if payload.get("timed_out") is True and not messages:
            emit_line(f"[WAIT_TIMEOUT] session_id={state.session_id}")
            return next_state, False
        for line in format_received_lines(messages):
            emit_line(line)
        return next_state, False

    return state, False


def parse_args(argv: tuple[str, ...]) -> PeerConfig:
    """Parse long-only CLI arguments for mock_peer.py."""
    parser = argparse.ArgumentParser(
        prog="mock_peer.py",
        description="Interactive PTY MCP mock peer for agentelegraph-mux-e2e",
        add_help=False,
    )
    parser.add_argument("--help", action="help")
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--role", required=True)
    parser.add_argument("--session-id", required=True)
    parser.add_argument("--vendor", default="mock")
    parser.add_argument("--workspace", required=True)
    parser.add_argument("--mcp-url", required=True)
    parsed = parser.parse_args(list(argv))
    return PeerConfig(
        run_id=parsed.run_id,
        role=parsed.role,
        session_id=parsed.session_id,
        vendor=parsed.vendor,
        workspace=parsed.workspace,
        mcp_url=parsed.mcp_url,
    )


def record_pid_file() -> None:
    """Persist current process PID to AGENTELEGRAPH_E2E_PID_FILE if configured."""
    pid_path = os.environ.get("AGENTELEGRAPH_E2E_PID_FILE", "").strip()
    if pid_path:
        Path(pid_path).write_text(f"{os.getpid()}\n", encoding="utf-8")


def install_signal_handlers() -> None:
    """Exit cleanly on SIGTERM/SIGINT."""
    def _stop(_signum: int, _frame: Any) -> None:
        emit_line("[SIGNAL] shutting down")
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGINT, _stop)


def run_interactive_peer(cfg: PeerConfig) -> int:
    """Connect, validate tools, register, and execute PTY commands."""
    record_pid_file()
    install_signal_handlers()
    emit_line(
        f"[BANNER] agentelegraph-e2e={cfg.run_id} role={cfg.role} "
        f"session_id={cfg.session_id} mcp_url={cfg.mcp_url}"
    )

    opener = build_no_proxy_opener()
    conn_init, init_result, conn_err = connect_mcp(
        opener,
        cfg.mcp_url,
        f"agentelegraph-e2e-{cfg.run_id}-{cfg.role}",
        timeout_seconds=15.0,
    )
    if conn_err is not None or conn_init is None or init_result is None:
        emit_line(f"[FATAL] MCP initialize failed: {conn_err}")
        return 1

    conn_listed, tools, list_err = list_mcp_tools(opener, conn_init, timeout_seconds=15.0)
    if list_err is not None:
        emit_line(f"[FATAL] tools/list failed: {list_err}")
        return 1

    tools_ok, present, _, val_err = validate_tool_definitions(tools)
    if not tools_ok:
        emit_line(f"[FATAL] tool schema verification failed: {val_err}")
        return 1
    emit_line(f"[TOOLS] {','.join(present)}")

    conn_registered, reg_ok, reg_payload, reg_err = call_mcp_tool(
        opener,
        conn_listed,
        "register",
        {
            "session_id": cfg.session_id,
            "vendor": cfg.vendor,
            "workspace": cfg.workspace,
            "mode": "listen",
            "description": f"agentelegraph-e2e {cfg.run_id} {cfg.role}",
        },
        timeout_seconds=15.0,
    )
    if not reg_ok or not isinstance(reg_payload, Mapping):
        emit_line(f"[FATAL] register failed: {reg_err}")
        return 1

    session_secret = str(reg_payload.get("session_secret", ""))
    if not session_secret:
        emit_line("[FATAL] register did not return session_secret")
        return 1

    active_peers = reg_payload.get("active_peers")
    peer_ids = (
        tuple(
            sorted(
                str(p.get("session_id", ""))
                for p in active_peers
                if isinstance(p, Mapping)
            )
        )
        if isinstance(active_peers, list)
        else ()
    )
    created = str(reg_payload.get("created", False)).lower()
    emit_line(
        f"[REGISTERED] session_id={cfg.session_id} created={created} "
        f"peers={','.join(peer_ids)}"
    )
    emit_line(f"[READY] {cfg.session_id}")

    state = PeerState(
        conn=conn_registered,
        session_id=cfg.session_id,
        session_secret=session_secret,
        last_sent_id=None,
    )
    while True:
        sys.stdout.write("agentelegraph-peer> ")
        sys.stdout.flush()
        raw_line = sys.stdin.readline()
        if raw_line == "":
            emit_line(f"[EOF] {state.session_id}")
            return 0
        cmd = parse_peer_command(raw_line)
        state, should_quit = handle_command(opener, state, cmd)
        if should_quit:
            return 0


if __name__ == "__main__":
    raise SystemExit(run_interactive_peer(parse_args(tuple(sys.argv[1:]))))
