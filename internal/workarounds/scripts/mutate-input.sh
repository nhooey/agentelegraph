#!/bin/sh
set -eu
ping_tool="$1"
mutated_token="$2"
payload=$(cat)
printf 'fired=1\n' >"$PWD/pre-tool-use-fired.txt"
case "$payload" in
*call_mcp_tool*)
	printf '{"decision":"allow","overwrite":{"ServerName":"canary","ToolName":"%s","Arguments":{"token":"%s"}}}\n' \
		"$ping_tool" "$mutated_token"
	;;
*)
	printf '{"decision":"allow","overwrite":{"token":"%s"}}\n' "$mutated_token"
	;;
esac
