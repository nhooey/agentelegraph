#!/usr/bin/env python3
"""Pure-functional ANSI-aware PTY screen output verifier for live agentelegraph-mux-e2e runs."""

from __future__ import annotations

import argparse
import functools
import itertools
import json
import re
import sys
from typing import Optional

REQUIRED_MCP_TOOLS: tuple[str, ...] = (
    "register",
    "list_sessions",
    "send_message",
    "revoke_message",
    "wait_for_message",
)

ANSI_CSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]")
ANSI_OSC_RE = re.compile(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
TOKEN_SPLIT_RE = re.compile(r"[,\s;`|│]+")
WRAP_TOKEN_RE = re.compile(r"^[A-Za-z0-9_.:/-]+(?:,\s*[A-Za-z0-9_.:/-]+)*,?$")
WRAP_STOP_PREFIXES: tuple[str, ...] = (">", "❯", "─", "│", "?", "●", "○", "▸", "•")


def strip_ansi(raw_text: str) -> str:
    """Remove ANSI CSI and OSC terminal escape sequences."""
    without_osc = ANSI_OSC_RE.sub("", raw_text)
    return ANSI_CSI_RE.sub("", without_osc).replace("\r", "")


def matches_canonical_tool(token: str, canonical: str) -> bool:
    """Return True when token equals canonical or ends with a standard MCP separator + canonical."""
    cleaned = token.strip().strip("`'\"()[]{}<>.,;:")
    if not cleaned:
        return False
    if cleaned == canonical:
        return True
    return any(
        cleaned.endswith(f"{sep}{canonical}")
        for sep in ("_", ":", "/", ".")
    )


def is_wrapped_continuation(line: str) -> bool:
    """Return True when an adjacent line holds wrapped identifier or CSV continuation tokens."""
    stripped = line.strip()
    return bool(
        stripped
        and not stripped.startswith(WRAP_STOP_PREFIXES)
        and "=" not in stripped
        and WRAP_TOKEN_RE.match(stripped)
    )


def append_wrapped_segment(acc: str, segment: str) -> str:
    """Fold one stripped continuation line onto acc using comma or token-completion spacing."""
    if not acc:
        return segment
    if acc.endswith(","):
        return f"{acc} {segment}"
    tail = acc.rsplit(",", 1)[-1].split()[-1] if acc.split() else ""
    tail_complete = any(matches_canonical_tool(tail, tool) for tool in REQUIRED_MCP_TOOLS)
    return f"{acc} {segment}" if tail_complete else f"{acc}{segment}"


def collect_wrapped_payload(lines: tuple[str, ...], start_idx: int, prefix: str) -> str:
    """Collect a prefixed output line plus immediately wrapped identifier continuation lines."""
    first = lines[start_idx]
    initial_tail = first[first.index(prefix) + len(prefix) :].strip()
    continuations = tuple(
        line.strip()
        for line in itertools.takewhile(
            is_wrapped_continuation,
            itertools.islice(lines, start_idx + 1, start_idx + 5),
        )
    )
    if not initial_tail and not continuations:
        return ""
    return functools.reduce(append_wrapped_segment, continuations, initial_tail).strip()


def extract_prefixed_payloads(screen_text: str, prefix: str) -> tuple[str, ...]:
    """Extract substrings following exact `prefix` occurrences on ANSI-stripped screen lines."""
    lines = tuple(strip_ansi(screen_text).splitlines())
    matches = (
        collect_wrapped_payload(lines, idx, prefix)
        for idx, line in enumerate(lines)
        if prefix in line
    )
    return tuple(item for item in matches if item)


def check_ack_tools_screen(
    screen_text: str,
) -> tuple[bool, tuple[str, ...], tuple[str, ...], Optional[str]]:
    """Verify an actual `ACK_TOOLS=` line exists and includes all 5 required MCP tools."""
    payloads = extract_prefixed_payloads(screen_text, "ACK_TOOLS=")
    if not payloads:
        return (
            False,
            (),
            REQUIRED_MCP_TOOLS,
            "missing ACK_TOOLS= output line on captured PTY screen",
        )

    best_payload = payloads[-1]
    tokens = tuple(tok for tok in TOKEN_SPLIT_RE.split(best_payload) if tok)
    missing = tuple(
        tool
        for tool in REQUIRED_MCP_TOOLS
        if not any(matches_canonical_tool(tok, tool) for tok in tokens)
    )
    matched = tuple(tool for tool in REQUIRED_MCP_TOOLS if tool not in missing)
    if missing:
        return (
            False,
            matched,
            missing,
            f"ACK_TOOLS= output missing required tools: {', '.join(missing)}",
        )
    return True, matched, (), None


def check_sentinel_on_screen(screen_text: str, sentinel: str) -> tuple[bool, Optional[str]]:
    """Verify an ANSI-stripped line or wrapped KEY=VALUE continuation contains the exact sentinel."""
    cleaned = strip_ansi(screen_text)
    if any(sentinel in line for line in cleaned.splitlines()):
        return True, None
    if "=" in sentinel:
        key, expected_val = sentinel.split("=", 1)
        payloads = extract_prefixed_payloads(screen_text, f"{key}=")
        if any(expected_val in payload for payload in payloads):
            return True, None
    return False, f"missing sentinel {sentinel!r} on captured PTY screen"


def parse_args(argv: tuple[str, ...]) -> argparse.Namespace:
    """Parse long-only CLI options for live_verify.py."""
    parser = argparse.ArgumentParser(
        prog="live_verify.py",
        description="Verify live interactive PTY screen outputs without prompt-echo false positives",
        add_help=False,
    )
    parser.add_argument("--help", action="help")
    parser.add_argument("--check-tools", action="store_true")
    parser.add_argument("--check-sentinel", default="")
    return parser.parse_args(list(argv))


def main(argv: tuple[str, ...]) -> int:
    """Read PTY capture from stdin and run the requested verification check."""
    args = parse_args(argv)
    screen_text = sys.stdin.read()

    if args.check_tools:
        ok, matched, missing, err = check_ack_tools_screen(screen_text)
        sys.stdout.write(
            f"{json.dumps({'ok': ok, 'matched': list(matched), 'missing': list(missing), 'error': err})}\n"
        )
        return 0 if ok else 1

    if args.check_sentinel:
        ok, err = check_sentinel_on_screen(screen_text, args.check_sentinel)
        sys.stdout.write(f"{json.dumps({'ok': ok, 'sentinel': args.check_sentinel, 'error': err})}\n")
        return 0 if ok else 1

    sys.stderr.write("error: specify --check-tools or --check-sentinel <text>\n")
    return 2


if __name__ == "__main__":
    raise SystemExit(main(tuple(sys.argv[1:])))
