#!/usr/bin/env bash
set -euo pipefail

# Mock `agy` binary used by `tests/mux_e2e_driver.rs` inside a real `tmux` pane to
# verify that `agentelegraph launch agy` detects `agy`'s exit banner over the PTY,
# cancels a real parked `wait(timeout_seconds: -1)` call on the broker,
# and lets the pane exit promptly with status 0 instead of hanging.

broker_url="${MOCK_AGY_BROKER_URL:?MOCK_AGY_BROKER_URL must be set}"
session_id="${MOCK_AGY_SESSION_ID:?MOCK_AGY_SESSION_ID must be set}"
workspace="${MOCK_AGY_WORKSPACE:?MOCK_AGY_WORKSPACE must be set}"
wait_output="${MOCK_AGY_WAIT_OUTPUT:?MOCK_AGY_WAIT_OUTPUT must be set}"

headers_file="$(mktemp)"
trap '[ ! -e "$headers_file" ] || rm -- "$headers_file"' EXIT

curl --silent --show-error --fail --noproxy '*' \
	--dump-header "$headers_file" \
	--output /dev/null \
	--header 'Accept: application/json, text/event-stream' \
	--header 'Content-Type: application/json' \
	--data '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"mock-agy-tmux","version":"1.0.0"}}}' \
	"$broker_url/mcp"

mcp_sid="$(awk 'tolower($1)=="mcp-session-id:"{gsub(/\r/,"",$2); print $2; exit}' "$headers_file")"

curl --silent --show-error --fail --noproxy '*' \
	--output /dev/null \
	--header 'Accept: application/json, text/event-stream' \
	--header 'Content-Type: application/json' \
	--header "Mcp-Session-Id: $mcp_sid" \
	--data '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
	"$broker_url/mcp"

curl --silent --show-error --fail --noproxy '*' \
	--output /dev/null \
	--header 'Accept: application/json, text/event-stream' \
	--header 'Content-Type: application/json' \
	--header "Mcp-Session-Id: $mcp_sid" \
	--data '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
	"$broker_url/mcp"

register_payload="$(jq --null-input --compact-output \
	--arg sid "$session_id" \
	--arg ws "$workspace" \
	'{jsonrpc:"2.0",id:3,method:"tools/call",params:{name:"register",arguments:{session_id:$sid,vendor:"antigravity",workspace:$ws,supports_claude_channel:false}}}')"

register_out="$(mktemp)"
trap '[ ! -e "$headers_file" ] || rm -- "$headers_file"; [ ! -e "$register_out" ] || rm -- "$register_out"' EXIT

curl --silent --show-error --fail --noproxy '*' \
	--output "$register_out" \
	--header 'Accept: application/json, text/event-stream' \
	--header 'Content-Type: application/json' \
	--header "Mcp-Session-Id: $mcp_sid" \
	--data "$register_payload" \
	"$broker_url/mcp"

# Cache the registered session_secret in XDG_STATE_HOME (mirroring SessionStart / PostToolUse hooks)
# so authenticated POST /waiters/cancel on PTY exit banner can prove session ownership.
session_secret="$(awk '/^data:/ {sub(/^data:[[:space:]]*/, ""); print}' "$register_out" | jq -r '.result.structuredContent.session_secret // (.result.content[0].text | fromjson | .session_secret) // empty' | head -n 1)"
if [ -n "$session_secret" ]; then
	state_root="${XDG_STATE_HOME:-$HOME/.local/state}"
	state_dir="$state_root/agentelegraph/antigravity"
	mkdir -p "$state_dir"
	jq --null-input --compact-output \
		--arg cid "mock-tmux-exit" \
		--arg sid "$session_id" \
		--arg sec "$session_secret" \
		'{conversation_id:$cid,session_id:$sid,session_secret:$sec,updated_at_ms:1000}' \
		>"$state_dir/mock-tmux-exit.json"
fi

# Park a real infinite `wait(timeout_seconds: -1)` call in the background.
curl --silent --show-error --noproxy '*' --max-time 8 \
	--header 'Accept: application/json, text/event-stream' \
	--header 'Content-Type: application/json' \
	--header "Mcp-Session-Id: $mcp_sid" \
	--data '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"wait","arguments":{"timeout_seconds":-1}}}' \
	"$broker_url/mcp" >"$wait_output" &
wait_pid="$!"

# Allow the broker to park the waiter before emitting the /exit banner.
sleep 0.2

printf '\033[2K\033[38;5;245mResume with -c '
printf '(or command below):\033[0m\n'
printf 'agy --conversation=mock-tmux-exit\n'

# Block waiting for the parked background MCP tool call to return, just like `agy`.
wait "$wait_pid"

if grep --quiet 'cancelled.*true' "$wait_output"; then
	exit 0
fi

printf 'MOCK_AGY_WAIT_NOT_CANCELLED\n' >&2
exit 77
