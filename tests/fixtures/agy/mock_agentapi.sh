#!/usr/bin/env sh
set -eu

if [ -n "${MOCK_AGENTAPI_LOG:-}" ]; then
	printf '%s\n' "$*" >>"${MOCK_AGENTAPI_LOG}"
fi

if [ "${MOCK_AGENTAPI_FAIL:-0}" = "1" ]; then
	printf 'mock agentapi failure\n' >&2
	exit 1
fi

exit 0
