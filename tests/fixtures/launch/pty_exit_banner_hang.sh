#!/bin/sh
set -eu
printf 'Assistant quoted: Resume with -c (or command below): inline\n'
printf '\033[2K\033[38;5;245mResume with -c '
printf '(or command below):\033[0m\n'
printf 'agy --conversation=conv-hang-1\n'
i=0
while [ ! -f "$MOCK_RELEASE_FILE" ]; do
	i=$((i + 1))
	if [ "$i" -ge 150 ]; then
		exit 99
	fi
	sleep 0.02
done
exit 7
