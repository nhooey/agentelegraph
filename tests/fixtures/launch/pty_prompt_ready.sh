#!/bin/sh
set -eu
printf '\033[2m? for shortcuts\033[0m\n'
if IFS= read -r line; then
	printf '%s\n' "$line" >"$MOCK_OUT_FILE"
	exit 0
fi
exit 42
