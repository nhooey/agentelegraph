#!/usr/bin/env python3
"""Pure-functional fake cmux CLI shim for mux_cmux.sh integration tests."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sys
from typing import Any, Mapping, Optional, Tuple


def parse_cli_args(raw_args: tuple[str, ...]) -> tuple[str, tuple[str, ...]]:
    """Strip leading --id-format <fmt> and return (subcommand, rest_args)."""
    args = (
        raw_args[2:]
        if len(raw_args) >= 2 and raw_args[0] == "--id-format"
        else raw_args
    )
    return (args[0], args[1:]) if args else ("", ())


def flag_val(args: tuple[str, ...], name: str, default: str = "") -> str:
    """Return the value immediately following `name` in `args`, or `default`."""
    try:
        idx = args.index(name)
    except ValueError:
        return default
    return args[idx + 1] if idx + 1 < len(args) else default


def append_pane_to_workspace(
    ws: Mapping[str, Any],
    ws_id: str,
    pane_num: int,
) -> Mapping[str, Any]:
    """Return workspace with a new terminal pane appended when its ID matches."""
    if ws.get("id") != ws_id:
        return ws
    new_pane = {
        "ref": f"pane:{pane_num}",
        "surfaces": [
            {
                "ref": f"surface:{pane_num}00",
                "pane_ref": f"pane:{pane_num}",
                "title": "new",
                "tty": "ttys011",
                "type": "terminal",
            }
        ],
    }
    return {**ws, "panes": [*ws.get("panes", ()), new_pane]}


def rename_surface_in_pane(
    pane: Mapping[str, Any],
    surf_ref: str,
    title: str,
) -> Mapping[str, Any]:
    """Return pane with matching surface title updated."""
    updated_surfaces = [
        {**s, "title": title} if s.get("ref") == surf_ref else s
        for s in pane.get("surfaces", ())
    ]
    return {**pane, "surfaces": updated_surfaces}


def rename_surface_in_workspace(
    ws: Mapping[str, Any],
    ws_id: str,
    surf_ref: str,
    title: str,
) -> Mapping[str, Any]:
    """Return workspace with matching surface title updated."""
    if ws.get("id") != ws_id:
        return ws
    updated_panes = [
        rename_surface_in_pane(p, surf_ref, title)
        for p in ws.get("panes", ())
    ]
    return {**ws, "panes": updated_panes}


def apply_cmux_command(
    state: Mapping[str, Any],
    cmd: str,
    rest: tuple[str, ...],
) -> Tuple[Optional[Mapping[str, Any]], str, str, int]:
    """Pure state transition returning (updated_state_or_None, stdout, stderr, exit_code)."""
    if cmd == "ping":
        return None, "", "", 0

    if cmd == "tree":
        payload = {"windows": [{"workspaces": state.get("workspaces", [])}]}
        return None, json.dumps(payload), "", 0

    if cmd == "new-workspace":
        next_num = int(state["next_id"])
        ws_id = f"RUN-WS-{next_num}"
        new_ws = {
            "id": ws_id,
            "ref": f"workspace:{next_num}",
            "title": flag_val(rest, "--name"),
            "description": flag_val(rest, "--description"),
            "panes": [
                {
                    "ref": f"pane:{next_num}0",
                    "surfaces": [
                        {
                            "ref": f"surface:{next_num}00",
                            "pane_ref": f"pane:{next_num}0",
                            "title": "shell",
                            "tty": "ttys010",
                            "type": "terminal",
                        }
                    ],
                }
            ],
        }
        updated = {
            **state,
            "next_id": next_num + 1,
            "workspaces": [*state.get("workspaces", ()), new_ws],
        }
        return updated, ws_id, "", 0

    if cmd == "new-pane":
        ws_id = flag_val(rest, "--workspace")
        next_num = int(state["next_id"])
        updated = {
            **state,
            "next_id": next_num + 1,
            "commands": [*state.get("commands", ()), {"cmd": cmd, "args": list(rest)}],
            "workspaces": [
                append_pane_to_workspace(ws, ws_id, next_num)
                for ws in state.get("workspaces", ())
            ],
        }
        return updated, "", "", 0

    if cmd == "respawn-pane":
        updated = {
            **state,
            "commands": [*state.get("commands", ()), {"cmd": cmd, "args": list(rest)}],
        }
        return updated, "", "", 0

    if cmd == "rename-tab":
        ws_id = flag_val(rest, "--workspace")
        surf = flag_val(rest, "--surface")
        title = flag_val(rest, "--title")
        updated = {
            **state,
            "workspaces": [
                rename_surface_in_workspace(ws, ws_id, surf, title)
                for ws in state.get("workspaces", ())
            ],
        }
        return updated, "", "", 0

    if cmd in {"send", "send-key"}:
        return None, "", "", 0

    if cmd == "read-screen":
        return None, "[BANNER] fake cmux screen", "", 0

    if cmd == "close-workspace":
        ws_id = flag_val(rest, "--workspace")
        recorded_commands = [*state.get("commands", ()), {"cmd": cmd, "args": list(rest)}]
        if ws_id == "USER-PREEXISTING-WS":
            return (
                None,
                "",
                "FORBIDDEN: attempted to close pre-existing user workspace",
                99,
            )
        updated = {
            **state,
            "commands": recorded_commands,
            "workspaces": [
                ws for ws in state.get("workspaces", ()) if ws.get("id") != ws_id
            ],
        }
        return updated, "", "", 0

    return None, "", "", 0


def main(argv: tuple[str, ...]) -> int:
    """Load fake server state, apply one cmux command, persist if changed, and emit output."""
    state_path = Path(os.environ["FAKE_CMUX_STATE"])
    state = json.loads(state_path.read_text(encoding="utf-8"))
    cmd, rest = parse_cli_args(argv)
    updated, stdout_line, stderr_line, exit_code = apply_cmux_command(state, cmd, rest)
    if updated is not None:
        state_path.write_text(json.dumps(updated), encoding="utf-8")
    if stdout_line:
        sys.stdout.write(f"{stdout_line}\n")
    if stderr_line:
        sys.stderr.write(f"{stderr_line}\n")
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main(tuple(sys.argv[1:])))
