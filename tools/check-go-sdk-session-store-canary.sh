#!/usr/bin/env bash
# 3-state retirement canary tracking upstream modelcontextprotocol/go-sdk#148
# (pluggable SessionStore support on StreamableHTTPHandler / StreamableHTTPOptions).
#
# Exit codes:
#   0 -> Workaround still needed: go-sdk does not yet expose a pluggable SessionStore
#        on StreamableHTTPOptions; keep internal/server/mcp_sessions.go.
#   1 -> Fixed upstream: go-sdk now exposes SessionStore on StreamableHTTPOptions;
#        evaluate retiring the synthetic handshake replay wrapper in mcp_sessions.go.
#   2 -> Inconclusive: go toolchain unavailable or `go doc` inspection failed.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if ! command -v go >/dev/null 2>&1; then
	printf 'inconclusive: go binary not found in PATH\n' >&2
	exit 2
fi

if ! doc_output="$(go -C "$repo_root" doc github.com/modelcontextprotocol/go-sdk/mcp.StreamableHTTPOptions 2>&1)"; then
	printf 'inconclusive: failed to inspect mcp.StreamableHTTPOptions: %s\n' "$doc_output" >&2
	exit 2
fi

if printf '%s\n' "$doc_output" | grep -Eq '\bSessionStore\b'; then
	printf 'fixed: mcp.StreamableHTTPOptions exposes SessionStore (upstream modelcontextprotocol/go-sdk#148 resolved)\n'
	exit 1
fi

printf 'still-needed: mcp.StreamableHTTPOptions does not yet expose SessionStore (upstream modelcontextprotocol/go-sdk#148)\n'
exit 0
