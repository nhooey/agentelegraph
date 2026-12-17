#!/usr/bin/env sh
set -eu

if [ -n "${MOCK_AGENTAPI_LOG:-}" ]; then
	printf '%s\n' "$*" >>"${MOCK_AGENTAPI_LOG}"
fi

if [ "${MOCK_AGENTAPI_FAIL:-0}" = "1" ]; then
	printf 'mock agentapi failure\n' >&2
	exit 1
fi

if [ "${1:-}" = "get-conversation-metadata" ]; then
	conv_id="${2:-}"
	if [ "${MOCK_AGENTAPI_NOT_FOUND:-}" = "all" ] || [ "${MOCK_AGENTAPI_NOT_FOUND:-}" = "${conv_id}" ]; then
		printf '{"response":{},"error":"rpc error: code = NotFound desc = not_found: trajectory not found: %s"}\n' "${conv_id}"
		exit 1
	fi
	project_id="${MOCK_AGENTAPI_PROJECT_ID:-desktop-app}"
	printf '{"response":{"conversationMetadata":{"metadata":{"projectId":"%s"}}}}\n' "${project_id}"
	exit 0
fi

exit 0
