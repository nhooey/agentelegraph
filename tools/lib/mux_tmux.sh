#!/usr/bin/env bash
# Isolated tmux backend adapter for agentelegraph-mux-e2e.
# Operates strictly on a dedicated `-L agentelegraph-e2e-<run-id>` socket with `-f /dev/null`.

_tmux_socket() {
	printf 'agentelegraph-e2e-%s' "${OPT_RUN_ID}"
}

_tmux_session() {
	printf 'agentelegraph-e2e-%s' "${OPT_RUN_ID}"
}

_tmux_pane_title() {
	local role="$1"
	printf 'agentelegraph-e2e-%s:%s' "${OPT_RUN_ID}" "${role}"
}

_tmux_exec() {
	local socket
	socket="$(_tmux_socket)"
	env --unset=TMUX --unset=TMUX_PANE tmux -L "${socket}" -f /dev/null "$@"
}

mux_init() {
	return 0
}

mux_require_bin() {
	if ! command -v tmux >/dev/null 2>&1; then
		printf 'error: tmux executable not found on PATH\n' >&2
		return 1
	fi
}

mux_observe() {
	local socket session prefix raw_windows="" raw_panes="" server_alive="false" session_exists="false"
	socket="$(_tmux_socket)"
	session="$(_tmux_session)"
	prefix="agentelegraph-e2e-${OPT_RUN_ID}:"

	if command -v tmux >/dev/null 2>&1 && _tmux_exec list-sessions -F '#{session_name}' >/dev/null 2>&1; then
		server_alive="true"
		if _tmux_exec has-session -t "=${session}" >/dev/null 2>&1; then
			session_exists="true"
			raw_windows="$(_tmux_exec list-windows -t "=${session}" -F '#{window_id}|@@|#{window_name}|@@|#{window_panes}' 2>/dev/null || true)"
			raw_panes="$(_tmux_exec list-panes -s -t "=${session}" -F '#{pane_id}|@@|#{window_name}|@@|#{pane_pid}|@@|#{pane_dead}|@@|#{pane_dead_status}|@@|#{pane_title}' 2>/dev/null || true)"
		fi
	fi

	jq --null-input --sort-keys \
		--arg socket "${socket}" \
		--arg session "${session}" \
		--arg prefix "${prefix}" \
		--argjson server_alive "${server_alive}" \
		--argjson session_exists "${session_exists}" \
		--arg raw_windows "${raw_windows}" \
		--arg raw_panes "${raw_panes}" \
		--from-file "${LIB_DIR}/tmux_observe.jq"
}

mux_ensure_session() {
	mux_require_bin
	local session cat_bin
	session="$(_tmux_session)"
	if _tmux_exec has-session -t "=${session}" >/dev/null 2>&1; then
		return 0
	fi
	cat_bin="$(command -v cat)"
	_tmux_exec new-session -d -s "${session}" -n "broker" -c "${RUN_DIR}" -x 160 -y 48 "${cat_bin}"
	_tmux_exec set-option -g remain-on-exit on
	_tmux_exec set-option -g allow-rename off
	_tmux_exec set-option -g -w automatic-rename off
}

_tmux_find_pane_json() {
	local role="$1"
	local obs
	obs="$(mux_observe)"
	jq --arg role "${role}" '.panes[] | select(.window_name == $role)' <<<"${obs}"
}

mux_ensure_pane() {
	local role="$1"
	local work_dir="$2"
	shift 2
	local session expected_title existing_json pane_id existing_title existing_alive new_pane_id
	session="$(_tmux_session)"
	expected_title="$(_tmux_pane_title "${role}")"

	existing_json="$(_tmux_find_pane_json "${role}")"
	if [[ -n "${existing_json}" ]]; then
		pane_id="$(jq --raw-output '.pane_id' <<<"${existing_json}")"
		existing_title="$(jq --raw-output '.title' <<<"${existing_json}")"
		existing_alive="$(jq --raw-output '.alive' <<<"${existing_json}")"
		if [[ "${existing_title}" == "${expected_title}" && "${existing_alive}" == "true" ]]; then
			return 0
		fi
		_tmux_exec respawn-pane -k -t "${pane_id}" -c "${work_dir}" "$@"
		_tmux_exec select-pane -t "${pane_id}" -T "${expected_title}"
		return 0
	fi

	new_pane_id="$(_tmux_exec new-window -d -P -F '#{pane_id}' -t "=${session}" -n "${role}" -c "${work_dir}" "$@")"
	_tmux_exec select-pane -t "${new_pane_id}" -T "${expected_title}"
}

_tmux_pane_id_for_role() {
	local role="$1"
	local obs pane_id
	obs="$(mux_observe)"
	pane_id="$(jq --raw-output --arg role "${role}" '.panes[] | select(.window_name == $role) | .pane_id' <<<"${obs}" | head --lines=1)"
	if [[ -z "${pane_id}" ]]; then
		printf 'error: tmux pane for role %s not found\n' "${role}" >&2
		return 1
	fi
	printf '%s' "${pane_id}"
}

mux_send_line() {
	local role="$1"
	local text="$2"
	local pane_id
	pane_id="$(_tmux_pane_id_for_role "${role}")"
	if [[ -n "${text}" ]]; then
		_tmux_exec send-keys -t "${pane_id}" -l -- "${text}"
		sleep 0.05
	fi
	_tmux_exec send-keys -t "${pane_id}" Enter
}

mux_send_key() {
	local role="$1"
	local key="$2"
	local pane_id tmux_key
	pane_id="$(_tmux_pane_id_for_role "${role}")"
	case "${key}" in
	enter | Enter)
		tmux_key="Enter"
		;;
	down | Down)
		tmux_key="Down"
		;;
	up | Up)
		tmux_key="Up"
		;;
	escape | Escape)
		tmux_key="Escape"
		;;
	*)
		tmux_key="${key}"
		;;
	esac
	_tmux_exec send-keys -t "${pane_id}" "${tmux_key}"
}

mux_capture_screen() {
	local role="$1"
	local pane_id
	pane_id="$(_tmux_pane_id_for_role "${role}")"
	_tmux_exec capture-pane -p -J -S -500 -t "${pane_id}"
}

mux_teardown_run() {
	local socket uid_val socket_dir socket_path attempt=0
	socket="$(_tmux_socket)"
	if [[ "${socket}" != "agentelegraph-e2e-${OPT_RUN_ID}" ]]; then
		printf 'error: refusing to kill unexpected tmux socket %s\n' "${socket}" >&2
		return 1
	fi
	if command -v tmux >/dev/null 2>&1 && _tmux_exec list-sessions >/dev/null 2>&1; then
		_tmux_exec kill-server >/dev/null 2>&1 || true
		while [[ ${attempt} -lt 20 ]]; do
			if ! _tmux_exec list-sessions >/dev/null 2>&1; then
				break
			fi
			sleep 0.1
			attempt=$((attempt + 1))
		done
	fi
	if ! command -v tmux >/dev/null 2>&1 || ! _tmux_exec list-sessions >/dev/null 2>&1; then
		uid_val="${UID:-$(id --user)}"
		socket_dir="${TMUX_TMPDIR:-/tmp}"
		socket_path="${socket_dir%/}/tmux-${uid_val}/${socket}"
		if [[ "${socket}" == "agentelegraph-e2e-${OPT_RUN_ID}" && -S "${socket_path}" ]]; then
			unlink "${socket_path}" 2>/dev/null || true
		fi
	fi
}
