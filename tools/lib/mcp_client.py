#!/usr/bin/env python3
"""Pure-functional Streamable HTTP MCP client and broker probe for agentelegraph-mux-e2e."""

from __future__ import annotations

import argparse
from dataclasses import dataclass, replace
import json
import socket
import sys
from types import MappingProxyType
from typing import Any, Mapping, Optional
import urllib.error
import urllib.request

EXPECTED_MCP_TOOLS: frozenset[str] = frozenset(
    {
        "list_sessions",
        "register",
        "revoke_message",
        "send_message",
        "wait_for_message",
    }
)


@dataclass(frozen=True)
class McpConnection:
    """Immutable Streamable HTTP MCP connection state."""

    mcp_url: str
    session_id: Optional[str]
    next_id: int


@dataclass(frozen=True)
class ProbeOutcome:
    """Result of validating MCP initialize and tools/list against a broker."""

    ok: bool
    server_name: str
    tools: tuple[str, ...]
    missing_tools: tuple[str, ...]
    error: Optional[str] = None


def parse_json_safe(raw: str) -> Optional[Any]:
    """Decode JSON text, returning None when invalid."""
    try:
        return json.loads(raw)
    except json.JSONDecodeError:
        return None


def parse_sse_data_lines(raw_text: str) -> tuple[Any, ...]:
    """Extract parsed JSON objects from SSE `data:` lines."""
    candidates = (
        line[5:].strip()
        for line in raw_text.splitlines()
        if line.startswith("data:")
    )
    parsed = (parse_json_safe(item) for item in candidates if item)
    return tuple(item for item in parsed if item is not None)


def parse_mcp_response_body(
    raw_text: str,
    content_type: str,
) -> tuple[Optional[Mapping[str, Any]], Optional[str]]:
    """Parse an MCP HTTP response body (JSON or SSE) into a mapping."""
    stripped = raw_text.strip()
    if not stripped:
        return None, None
    if "text/event-stream" in content_type or stripped.startswith("data:") or stripped.startswith(":"):
        events = parse_sse_data_lines(stripped)
        if not events:
            return None, f"no JSON-RPC data frame in SSE body: {stripped[:200]!r}"
        last = events[-1]
        if isinstance(last, Mapping):
            return MappingProxyType(dict(last)), None
        return None, f"expected JSON object in SSE frame, got {type(last).__name__}"
    parsed = parse_json_safe(stripped)
    if isinstance(parsed, Mapping):
        return MappingProxyType(dict(parsed)), None
    return None, f"expected JSON object in MCP response, got {stripped[:200]!r}"


def validate_tool_definitions(
    tools: tuple[Mapping[str, Any], ...],
) -> tuple[bool, tuple[str, ...], tuple[str, ...], Optional[str]]:
    """Verify that the MCP tool list contains all five expected agentelegraph tools with schemas."""
    by_name = {
        str(tool.get("name", "")): tool
        for tool in tools
        if isinstance(tool, Mapping) and isinstance(tool.get("name"), str)
    }
    present = tuple(sorted(by_name.keys()))
    missing = tuple(sorted(EXPECTED_MCP_TOOLS.difference(by_name.keys())))
    if missing:
        return False, present, missing, f"missing expected MCP tools: {', '.join(missing)}"

    invalid_schemas = tuple(
        name
        for name in sorted(EXPECTED_MCP_TOOLS)
        if not isinstance(by_name[name].get("inputSchema"), Mapping)
        or by_name[name]["inputSchema"].get("type") != "object"
        or not isinstance(by_name[name].get("description"), str)
        or not by_name[name]["description"].strip()
    )
    if invalid_schemas:
        return (
            False,
            present,
            (),
            f"tools with invalid schema or empty description: {', '.join(invalid_schemas)}",
        )
    return True, present, (), None


def unwrap_tool_call_result(
    rpc_envelope: Mapping[str, Any],
) -> tuple[bool, Any, Optional[str]]:
    """Extract tool payload and error status from a JSON-RPC tools/call response."""
    if "error" in rpc_envelope and rpc_envelope["error"] is not None:
        return False, None, f"JSON-RPC error: {json.dumps(rpc_envelope['error'])}"
    result = rpc_envelope.get("result")
    if not isinstance(result, Mapping):
        return False, None, f"missing result object in JSON-RPC response: {rpc_envelope}"
    is_error = result.get("isError") is True
    content = result.get("content")
    text_blocks = (
        tuple(
            block.get("text", "")
            for block in content
            if isinstance(block, Mapping) and isinstance(block.get("text"), str)
        )
        if isinstance(content, list)
        else ()
    )
    joined_text = "\n".join(text_blocks)
    if is_error:
        return False, None, joined_text or "MCP tool returned isError=true"
    parsed = parse_json_safe(joined_text)
    if parsed is not None:
        return True, parsed, None
    return True, joined_text, None


def build_no_proxy_opener() -> urllib.request.OpenerDirector:
    """Create a urllib opener bypassing system proxies for loopback broker traffic."""
    return urllib.request.build_opener(urllib.request.ProxyHandler({}))


def post_jsonrpc(
    opener: urllib.request.OpenerDirector,
    mcp_url: str,
    payload: Mapping[str, Any],
    session_id: Optional[str],
    timeout_seconds: float,
) -> tuple[Optional[str], Optional[Mapping[str, Any]], Optional[str]]:
    """Send a JSON-RPC request over Streamable HTTP MCP and parse its response."""
    encoded = json.dumps(payload).encode("utf-8")
    base_headers = {
        "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
    }
    headers = (
        {**base_headers, "Mcp-Session-Id": session_id}
        if session_id
        else base_headers
    )
    request = urllib.request.Request(
        mcp_url,
        data=encoded,
        headers=headers,
        method="POST",
    )
    try:
        with opener.open(request, timeout=timeout_seconds) as response:
            returned_sid = response.headers.get("mcp-session-id") or session_id
            content_type = response.headers.get("content-type") or ""
            raw_body = response.read().decode("utf-8", errors="replace")
            parsed, err = parse_mcp_response_body(raw_body, content_type)
            return returned_sid, parsed, err
    except urllib.error.HTTPError as exc:
        body = exc.read().decode("utf-8", errors="replace")
        return session_id, None, f"HTTP {exc.code} from {mcp_url}: {body[:200]}"
    except urllib.error.URLError as exc:
        return session_id, None, f"connection error to {mcp_url}: {exc.reason}"
    except OSError as exc:
        return session_id, None, f"I/O error talking to {mcp_url}: {exc}"


def connect_mcp(
    opener: urllib.request.OpenerDirector,
    mcp_url: str,
    client_name: str,
    timeout_seconds: float = 15.0,
) -> tuple[Optional[McpConnection], Optional[Mapping[str, Any]], Optional[str]]:
    """Perform MCP initialize and notifications/initialized handshake."""
    init_payload = {
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": client_name,
                "version": "0.1.0",
            },
        },
    }
    sid, init_resp, err = post_jsonrpc(opener, mcp_url, init_payload, None, timeout_seconds)
    if err is not None:
        return None, None, err
    if init_resp is None or not isinstance(init_resp.get("result"), Mapping):
        return None, None, f"invalid initialize response: {init_resp}"

    notif_payload = {
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
    }
    sid2, _, notif_err = post_jsonrpc(opener, mcp_url, notif_payload, sid, timeout_seconds)
    if notif_err is not None:
        return None, None, notif_err
    return McpConnection(mcp_url=mcp_url, session_id=sid2, next_id=2), init_resp["result"], None


def list_mcp_tools(
    opener: urllib.request.OpenerDirector,
    conn: McpConnection,
    timeout_seconds: float = 15.0,
) -> tuple[McpConnection, tuple[Mapping[str, Any], ...], Optional[str]]:
    """Call tools/list and return updated connection plus tool definitions."""
    payload = {
        "jsonrpc": "2.0",
        "id": conn.next_id,
        "method": "tools/list",
        "params": {},
    }
    next_conn = replace(conn, next_id=conn.next_id + 1)
    _, resp, err = post_jsonrpc(opener, conn.mcp_url, payload, conn.session_id, timeout_seconds)
    if err is not None:
        return next_conn, (), err
    if resp is None or not isinstance(resp.get("result"), Mapping):
        return next_conn, (), f"invalid tools/list response: {resp}"
    raw_tools = resp["result"].get("tools")
    if not isinstance(raw_tools, list):
        return next_conn, (), f"tools/list missing tools array: {resp}"
    return next_conn, tuple(t for t in raw_tools if isinstance(t, Mapping)), None


def call_mcp_tool(
    opener: urllib.request.OpenerDirector,
    conn: McpConnection,
    tool_name: str,
    arguments: Mapping[str, Any],
    timeout_seconds: float = 30.0,
) -> tuple[McpConnection, bool, Any, Optional[str]]:
    """Invoke a single MCP tool and return (next_conn, ok, payload, error)."""
    payload = {
        "jsonrpc": "2.0",
        "id": conn.next_id,
        "method": "tools/call",
        "params": {
            "name": tool_name,
            "arguments": dict(arguments),
        },
    }
    next_conn = replace(conn, next_id=conn.next_id + 1)
    _, resp, err = post_jsonrpc(opener, conn.mcp_url, payload, conn.session_id, timeout_seconds)
    if err is not None:
        return next_conn, False, None, err
    if resp is None:
        return next_conn, False, None, "empty response from tools/call"
    ok, unpacked, call_err = unwrap_tool_call_result(resp)
    return next_conn, ok, unpacked, call_err


def probe_mcp_endpoint(mcp_url: str, timeout_seconds: float) -> ProbeOutcome:
    """Probe MCP initialize and tools/list to verify all 5 broker tools and schemas."""
    opener = build_no_proxy_opener()
    conn, init_result, conn_err = connect_mcp(
        opener,
        mcp_url,
        "agentelegraph-mux-e2e-probe",
        timeout_seconds,
    )
    if conn_err is not None or conn is None or init_result is None:
        return ProbeOutcome(
            ok=False,
            server_name="",
            tools=(),
            missing_tools=tuple(sorted(EXPECTED_MCP_TOOLS)),
            error=conn_err or "MCP handshake failed",
        )
    server_info = init_result.get("serverInfo")
    server_name = (
        str(server_info.get("name", ""))
        if isinstance(server_info, Mapping)
        else ""
    )
    _, tools, list_err = list_mcp_tools(opener, conn, timeout_seconds)
    if list_err is not None:
        return ProbeOutcome(
            ok=False,
            server_name=server_name,
            tools=(),
            missing_tools=tuple(sorted(EXPECTED_MCP_TOOLS)),
            error=list_err,
        )
    valid, present, missing, val_err = validate_tool_definitions(tools)
    return ProbeOutcome(
        ok=valid and server_name == "agentelegraph",
        server_name=server_name,
        tools=present,
        missing_tools=missing,
        error=val_err
        if not valid
        else (None if server_name == "agentelegraph" else f"unexpected serverInfo.name={server_name!r}"),
    )


def pick_free_loopback_port() -> int:
    """Bind an ephemeral loopback TCP socket and return its port number."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def parse_args(argv: tuple[str, ...]) -> argparse.Namespace:
    """Parse CLI arguments using long-form options only."""
    parser = argparse.ArgumentParser(
        prog="mcp_client.py",
        description="MCP probe and ephemeral port selector for agentelegraph-mux-e2e",
        add_help=False,
    )
    parser.add_argument("--help", action="help")
    parser.add_argument("--pick-port", action="store_true")
    parser.add_argument("--probe-mcp", action="store_true")
    parser.add_argument("--url", default="")
    parser.add_argument("--timeout-seconds", type=float, default=15.0)
    return parser.parse_args(list(argv))


def main(argv: tuple[str, ...]) -> int:
    """Run requested MCP client utility mode."""
    args = parse_args(argv)
    if args.pick_port:
        sys.stdout.write(f"{pick_free_loopback_port()}\n")
        return 0
    if args.probe_mcp:
        if not args.url:
            sys.stderr.write("error: --url is required with --probe-mcp\n")
            return 2
        outcome = probe_mcp_endpoint(args.url, args.timeout_seconds)
        payload = {
            "ok": outcome.ok,
            "server_name": outcome.server_name,
            "tools": list(outcome.tools),
            "missing_tools": list(outcome.missing_tools),
            "error": outcome.error,
        }
        sys.stdout.write(f"{json.dumps(payload)}\n")
        return 0 if outcome.ok else 1
    sys.stderr.write("error: specify --pick-port or --probe-mcp\n")
    return 2


if __name__ == "__main__":
    raise SystemExit(main(tuple(sys.argv[1:])))
