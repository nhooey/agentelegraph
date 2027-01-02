#!/bin/sh
set -eu
marker_file="$1"
response_file="$2"
cat >/dev/null
printf 'fired=1\n' >"$PWD/$marker_file"
cat "$PWD/$response_file"
