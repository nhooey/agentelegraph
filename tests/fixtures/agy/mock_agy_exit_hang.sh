#!/usr/bin/env bash
set -euo pipefail

# Mock `agy` binary used by `tests/launch_cli.rs` to verify that
# `agentelegraph launch agy` detects `agy`'s two-line exit footer over a PTY,
# cancels the parked waiter via `POST /waiters/cancel`, and propagates
# the child exit code cleanly.

release_file="${MOCK_AGY_RELEASE_FILE:?MOCK_AGY_RELEASE_FILE must be set}"
exit_code="${MOCK_AGY_EXIT_CODE:-0}"
conversation_id="${MOCK_AGY_CONVERSATION_ID:-mock-conv-0001}"

# Optional mid-session inline quote of the exit banner string to prove inline prose
# neither triggers early cancellation nor consumes the single-shot exit-cancel latch.
if [ -n "${MOCK_AGY_INLINE_NOISE:-}" ]; then
	printf 'Assistant quoted: Resume with -c (or command below): inline\n'
	printf '+pub const AGY_EXIT_BANNER: &str = "Resume with -c (or command below):";\n'
	sleep 0.15
	if [ -f "$release_file" ]; then
		printf 'MOCK_AGY_EARLY_FALSE_POSITIVE_CANCEL\n' >&2
		exit 98
	fi
fi

# Emit the two-line exit footer with ANSI styling split across writes, matching Ink TUI output.
printf '\033[2K\033[38;5;245mResume with -c '
printf '(or command below):\033[0m\n'
printf 'agy --conversation=%s\n' "$conversation_id"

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
