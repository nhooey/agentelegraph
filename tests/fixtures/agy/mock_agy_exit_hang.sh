#!/usr/bin/env bash
set -euo pipefail

# Mock `agy` binary used by `tests/launch_cli.rs` to verify that
# `agentelegraph launch agy` detects `agy`'s exit banner over a PTY,
# cancels the parked waiter via `POST /waiters/cancel`, and propagates
# the child exit code cleanly.

release_file="${MOCK_AGY_RELEASE_FILE:?MOCK_AGY_RELEASE_FILE must be set}"
exit_code="${MOCK_AGY_EXIT_CODE:-0}"

# Emit the exit banner with ANSI styling split across writes, matching Ink TUI output.
printf '\033[2K\033[38;5;245mResume with -c '
printf '(or command below):\033[0m\n'
printf 'agy --conversation=mock-conv-0001\n'

# Block just like `agy` waiting on a parked background MCP tool until released.
attempts=0
while [ ! -f "$release_file" ]; do
	attempts=$((attempts + 1))
	if [ "$attempts" -ge 250 ]; then
		printf 'MOCK_AGY_TIMED_OUT\n' >&2
		exit 99
	fi
	sleep 0.02
done

exit "$exit_code"
