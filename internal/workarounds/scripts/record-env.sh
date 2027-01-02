#!/bin/sh
set -eu
out="$PWD/session-start-env.txt"
printf 'ls_address=%s\ncsrf_token=%s\nconversation_id=%s\n' \
	"${ANTIGRAVITY_LS_ADDRESS:+1}" \
	"${ANTIGRAVITY_CSRF_TOKEN:+1}" \
	"${ANTIGRAVITY_CONVERSATION_ID:+1}" >"$out.tmp"
mv "$out.tmp" "$out"
printf '{}\n'
