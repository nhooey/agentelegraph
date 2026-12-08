#!/usr/bin/env bash
set -euo pipefail

# Mock `agy` binary used by `tests/launch_cli.rs` to verify deterministic
# post-`tools/list` prompt injection (and bounded fallback timeout) over a PTY.

argv_file="${MOCK_AGY_ARGV_FILE:?MOCK_AGY_ARGV_FILE must be set}"
event_log="${MOCK_AGY_EVENT_LOG:?MOCK_AGY_EVENT_LOG must be set}"
do_mcp="${MOCK_AGY_DO_MCP_DISCOVERY:-1}"
mcp_delay="${MOCK_AGY_MCP_DELAY_SECS:-0.35}"
prompt_marker="${MOCK_AGY_PROMPT_MARKER:-? for shortcuts}"

printf '%s\n' "$@" >"$argv_file"

# Emit the Ink TUI readiness prompt with ANSI styling.
printf '\033[2K\033[2m%s\033[0m\n' "$prompt_marker"

mcp_pid=""
if [ "$do_mcp" = "1" ]; then
	broker_url="${MOCK_AGY_BROKER_URL:?MOCK_AGY_BROKER_URL must be set}"
	(
		sleep "$mcp_delay"
		headers_file="$(mktemp)"
		trap '[ ! -e "$headers_file" ] || rm -- "$headers_file"' EXIT

		curl --silent --show-error --fail --noproxy '*' \
			--dump-header "$headers_file" \
			--output /dev/null \
			--header 'Accept: application/json, text/event-stream' \
			--header 'Content-Type: application/json' \
			--data '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"mock-agy","version":"1.0.0"}}}' \
			"$broker_url/mcp"

		mcp_sid="$(awk 'tolower($1)=="mcp-session-id:"{gsub(/\r/,"",$2); print $2; exit}' "$headers_file")"

		curl --silent --show-error --fail --noproxy '*' \
			--output /dev/null \
			--header 'Accept: application/json, text/event-stream' \
			--header 'Content-Type: application/json' \
			--header "Mcp-Session-Id: $mcp_sid" \
			--data '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
			"$broker_url/mcp"

		printf 'before_tools_list\n' >>"$event_log"

		curl --silent --show-error --fail --noproxy '*' \
			--output /dev/null \
			--header 'Accept: application/json, text/event-stream' \
			--header 'Content-Type: application/json' \
			--header "Mcp-Session-Id: $mcp_sid" \
			--data '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
			"$broker_url/mcp"

		printf 'after_tools_list\n' >>"$event_log"
	) &
	mcp_pid="$!"
fi

if IFS= read -r -t 5 injected_line; then
	# Strip any trailing CR in case raw PTY mode delivered CRLF.
	injected_line="${injected_line%$'\r'}"
	bp_start=$'\033[200~'
	bp_end=$'\033[201~'
	if [[ "$injected_line" == "${bp_start}"* ]]; then
		printf 'bracketed_paste:1\n' >>"$event_log"
		injected_line="${injected_line#"$bp_start"}"
		if [[ "$injected_line" == *"${bp_end}" ]]; then
			injected_line="${injected_line%"$bp_end"}"
			printf 'prompt_received:%s\n' "$injected_line" >>"$event_log"
		else
			printf 'prompt_received:%s\n' "$injected_line" >>"$event_log"
			while IFS= read -r -t 5 cont_line; do
				cont_line="${cont_line%$'\r'}"
				if [[ "$cont_line" == *"${bp_end}" ]]; then
					cont_line="${cont_line%"$bp_end"}"
					printf 'prompt_received_cont:%s\n' "$cont_line" >>"$event_log"
					break
				fi
				printf 'prompt_received_cont:%s\n' "$cont_line" >>"$event_log"
			done
		fi
	else
		printf 'prompt_received:%s\n' "$injected_line" >>"$event_log"
	fi
else
	printf 'prompt_timeout\n' >>"$event_log"
	if [ -n "$mcp_pid" ]; then
		wait "$mcp_pid" || true
	fi
	exit 42
fi

if [ -n "$mcp_pid" ]; then
	wait "$mcp_pid"
fi
