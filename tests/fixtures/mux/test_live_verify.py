#!/usr/bin/env python3
"""Unit test suite for tools/lib/live_verify.py ANSI-stripped screen verification."""

from __future__ import annotations

import json
import subprocess
import sys


def run_checks(lib_dir: str) -> int:
    """Load live_verify and assert prompt-echo rejection and wrapped-line handling."""
    if lib_dir not in sys.path:
        sys.path = [lib_dir, *sys.path]

    import live_verify  # noqa: PLC0415

    # 1. Echoed instructions mentioning ACK_TOOLS and all 5 tool names without an ACK_TOOLS= line must fail.
    prompt_only_screen = (
        "> Inspect every active MCP tool exposed by this session's agentelegraph or broker server "
        "and print one plain line beginning with the 9-letter prefix ACK_TOOLS immediately followed "
        "by an equals sign and all callable MCP tool names.\n"
        "(must NOT pass: register, list_sessions, send_message, revoke_message, wait_for_message)\n"
    )
    ok1, _, missing1, err1 = live_verify.check_ack_tools_screen(prompt_only_screen)
    assert ok1 is False
    assert len(missing1) == 5
    assert err1 is not None and err1.startswith("missing ACK_TOOLS=")

    # 2. ACK_TOOLS= line missing revoke_message must fail and report missing tools.
    partial_ack_screen = (
        "ACK_TOOLS=mcp_agentelegraph-e2e_broker_register, "
        "mcp_agentelegraph-e2e_broker_list_sessions, "
        "mcp_agentelegraph-e2e_broker_send_message, "
        "mcp_agentelegraph-e2e_broker_wait_for_message\n"
    )
    ok2, matched2, missing2, err2 = live_verify.check_ack_tools_screen(partial_ack_screen)
    assert ok2 is False
    assert missing2 == ("revoke_message",)
    assert err2 is not None and "revoke_message" in err2 and "register" in matched2

    # 3. ANSI-styled ACK_TOOLS= line with Antigravity or Claude Code prefixes must pass.
    agy_ansi_screen = (
        prompt_only_screen
        + "\x1b[32mACK_TOOLS=mcp_agentelegraph-e2e_broker_register, "
        + "mcp_agentelegraph-e2e_broker_list_sessions, "
        + "mcp_agentelegraph-e2e_broker_send_message, "
        + "mcp_agentelegraph-e2e_broker_revoke_message, "
        + "mcp_agentelegraph-e2e_broker_wait_for_message\x1b[0m\n"
    )
    ok3, matched3, missing3, err3 = live_verify.check_ack_tools_screen(agy_ansi_screen)
    assert ok3 is True and missing3 == () and err3 is None and len(matched3) == 5

    claude_screen = (
        "ACK_TOOLS=mcp__agentelegraph__register, mcp__agentelegraph__list_sessions, "
        "mcp__agentelegraph__send_message, mcp__agentelegraph__revoke_message, "
        "mcp__agentelegraph__wait_for_message\n"
    )
    ok4, _, missing4, _ = live_verify.check_ack_tools_screen(claude_screen)
    assert ok4 is True and missing4 == ()

    # 3b. Hard-wrapped Ink continuation lines pass when wrapped cleanly, and prose after incomplete ACK_TOOLS= still fails.
    wrapped_agy_screen = (
        "  ACK_TOOLS=mcp_agentelegraph-e2e_broker_register, mcp_agentelegraph-e2e_broker_list_sessions,\n"
        "  mcp_agentelegraph-e2e_broker_send_message, mcp_agentelegraph-\n"
        "  e2e_broker_revoke_message, mcp_agentelegraph-e2e_broker_wait_for_message\n"
    )
    ok_wrap, _, missing_wrap, _ = live_verify.check_ack_tools_screen(wrapped_agy_screen)
    assert ok_wrap is True and missing_wrap == ()

    wrapped_claude_screen = (
        "⏺ ACK_TOOLS=mcp__agentelegraph__list_sessions,mcp__agentelegraph__register,"
        "mcp__agentelegraph__revoke_message,mcp__agentelegraph__send_message,mcp__agentelegrap\n"
        "  h__wait_for_message\n"
    )
    ok_wrap_c, _, missing_wrap_c, _ = live_verify.check_ack_tools_screen(wrapped_claude_screen)
    assert ok_wrap_c is True and missing_wrap_c == ()

    incomplete_with_prose = (
        "  ACK_TOOLS=register, list_sessions, send_message\n"
        "  I am missing revoke_message and wait_for_message here.\n"
    )
    ok_prose, _, missing_prose, _ = live_verify.check_ack_tools_screen(incomplete_with_prose)
    assert ok_prose is False and missing_prose == ("revoke_message", "wait_for_message")

    # 4. Sentinel check rejects prompt text describing ROUND_TRIP + _DONE=<nonce>.
    nonce = "e2e-nonce-test-99"
    prompt_roundtrip = (
        f"> Send a message joining PING with {nonce}. Once received print ROUND_TRIP with _DONE={nonce}.\n"
    )
    ok_s1, _ = live_verify.check_sentinel_on_screen(prompt_roundtrip, f"ROUND_TRIP_DONE={nonce}")
    assert ok_s1 is False

    ok_s2, _ = live_verify.check_sentinel_on_screen(
        prompt_roundtrip + f"\x1b[1mROUND_TRIP_DONE={nonce}\x1b[0m\n",
        f"ROUND_TRIP_DONE={nonce}",
    )
    assert ok_s2 is True

    # 4b. Wrapped ROUND_TRIP_DONE=<nonce> sentinels (mid-nonce wrap and post-= wrap) must also pass,
    # while empty prefix followed by prose must still fail.
    ok_s3, _ = live_verify.check_sentinel_on_screen(
        "  ROUND_TRIP_DONE=e2e-nonce-\n  test-99\n",
        f"ROUND_TRIP_DONE={nonce}",
    )
    assert ok_s3 is True

    ok_s4, _ = live_verify.check_sentinel_on_screen(
        f"  ROUND_TRIP_DONE=\n  {nonce}\n",
        f"ROUND_TRIP_DONE={nonce}",
    )
    assert ok_s4 is True

    ok_empty_tools, _, missing_empty, _ = live_verify.check_ack_tools_screen(
        "ACK_TOOLS=\nI do not have register, list_sessions, send_message, revoke_message, wait_for_message.\n"
    )
    assert ok_empty_tools is False and len(missing_empty) == 5

    # 5. CLI entrypoint smoke check for --check-tools failure exit 1.
    proc = subprocess.run(
        [sys.executable, f"{lib_dir}/live_verify.py", "--check-tools"],
        input=prompt_only_screen,
        text=True,
        capture_output=True,
        check=False,
    )
    assert proc.returncode == 1, proc.stderr
    parsed = json.loads(proc.stdout)
    assert parsed["ok"] is False and len(parsed["missing"]) == 5

    sys.stdout.write("LIVE_VERIFY_UNIT_OK\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(run_checks(sys.argv[1]))
