#!/usr/bin/env bash
# Role-isolated process launcher for agentelegraph-mux-e2e panes.
# Clears inherited parent-agent and multiplexer env vars, records PID, sets cwd, and execs target.
set -euo pipefail

pid_file=""
work_dir=""
extra_envs=()

while [[ $# -gt 0 ]]; do
	case "$1" in
	--pid-file)
		pid_file="$2"
		shift 2
		;;
	--work-dir)
		work_dir="$2"
		shift 2
		;;
	--env)
		extra_envs+=("$2")
		shift 2
		;;
	--)
		shift
		break
		;;
	*)
		printf 'role_launcher.sh: unexpected argument: %s\n' "$1" >&2
		exit 2
		;;
	esac
done

if [[ -z "${pid_file}" || -z "${work_dir}" || $# -eq 0 ]]; then
	printf 'role_launcher.sh: --pid-file, --work-dir, and target command after -- are required\n' >&2
	exit 2
fi

unset \
	ANTIGRAVITY_CONVERSATION_ID \
	ANTIGRAVITY_LS_ADDRESS \
	ANTIGRAVITY_CSRF_TOKEN \
	CLAUDECODE \
	CLAUDE_CODE_ENTRYPOINT \
	CLAUDE_CODE_SSE_PORT \
	CODEX_CI \
	OPENCODE \
	TMUX \
	TMUX_PANE \
	CMUX_WORKSPACE_ID \
	CMUX_SURFACE_ID \
	CMUX_TAB_ID \
	CMUX_SOCKET_PATH \
	AGENTELEGRAPH_LAUNCH_MODE \
	AGENTELEGRAPH_LAUNCH_NAME \
	AGENTELEGRAPH_URL \
	AGENTELEGRAPH_HOST \
	AGENTELEGRAPH_PORT \
	AGENTELEGRAPH_MCP_PATH \
	AGENTELEGRAPH_DB_PATH || true

for entry in "${extra_envs[@]+"${extra_envs[@]}"}"; do
	export "${entry?}"
done

printf '%s\n' "$$" >"${pid_file}"
cd "${work_dir}"
exec "$@"
