#!/usr/bin/env python3
"""Unit test suite for tools/lib/mcp_client.py and tools/lib/mock_peer.py pure helpers."""

from __future__ import annotations

import sys


def run_checks(lib_dir: str) -> int:
    """Load tools/lib modules and verify pure parsing and validation helpers."""
    if lib_dir not in sys.path:
        sys.path = [lib_dir, *sys.path]

    import mcp_client  # noqa: PLC0415
    import mock_peer  # noqa: PLC0415

    # 1. Parse JSON and SSE MCP response frames cleanly.
    plain, err1 = mcp_client.parse_mcp_response_body(
        '{"result":{"ok":true}}',
        "application/json",
    )
    assert err1 is None and plain is not None and plain["result"]["ok"] is True

    sse, err2 = mcp_client.parse_mcp_response_body(
        ': keepalive\n\nevent: message\ndata: {"result":{"tools":[]}}\n\n',
        "text/event-stream",
    )
    assert err2 is None and sse is not None and sse["result"]["tools"] == []

    # 2. Validate tool definitions catch missing revoke_message or wait_for_message.
    complete = tuple(
        {"name": name, "description": f"desc for {name}", "inputSchema": {"type": "object"}}
        for name in sorted(mcp_client.EXPECTED_MCP_TOOLS)
    )
    ok, present, missing, val_err = mcp_client.validate_tool_definitions(complete)
    assert ok is True and missing == () and val_err is None
    assert set(present) == mcp_client.EXPECTED_MCP_TOOLS

    incomplete = tuple(t for t in complete if t["name"] != "revoke_message")
    ok2, _, missing2, val_err2 = mcp_client.validate_tool_definitions(incomplete)
    assert ok2 is False and missing2 == ("revoke_message",) and val_err2 is not None
    assert "revoke_message" in val_err2

    # 3. Parse interactive mock peer PTY commands cleanly.
    assert mock_peer.parse_peer_command("wait 30 tag-1").target == "tag-1"
    assert mock_peer.parse_peer_command("send peer-b hello world").target == "peer-b"
    assert mock_peer.parse_peer_command("send peer-b hello world").argument == "hello world"
    assert mock_peer.parse_peer_command("revoke last").argument == "last"
    assert mock_peer.resolve_revoke_message_id("last", 42) == 42
    assert mock_peer.resolve_revoke_message_id("17", 42) == 17
    assert mock_peer.resolve_revoke_message_id("not-a-number", 42) is None

    sys.stdout.write("PY_UNIT_OK\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(run_checks(sys.argv[1]))
