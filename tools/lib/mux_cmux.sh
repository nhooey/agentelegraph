#!/usr/bin/env bash
# cmux backend adapter for agentelegraph-mux-e2e.
# Strictly scopes all workspace/surface mutations and teardown to workspaces tagged for <run-id>.

_cmux_ws_title() {
	printf 'agentelegraph-e2e (%s)' "${OPT_RUN_ID}"
}

_cmux_ws_desc() {
	printf 'agentelegraph-e2e run=%s scenario=%s' "${OPT_RUN_ID}" "${OPT_SCENARIO}"
}

_cmux_pane_prefix() {
	printf 'agentelegraph-e2e (%s): ' "${OPT_RUN_ID}"
}

_cmux_pane_title() {
	local role="$1"
	printf 'agentelegraph-e2e (%s): %s' "${OPT_RUN_ID}" "${role}"
}

_cmux_state_file() {
	printf '%s/cmux-state.json' "${RUN_DIR}"
}

mux_init() {
	return 0
}

mux_require_bin() {
	if ! command -v cmux >/dev/null 2>&1; then
		printf 'error: cmux executable not found on PATH\n' >&2
		return 1
	fi
}

_cmux_pids_json() {
	local pids_dir="${RUN_DIR}/pids"
	local pid_obj="{}"
	local alive_obj="{}"
	local file role pid="" raw_pid=""
	if [[ -d "${pids_dir}" ]]; then
		shopt -s nullglob
		for file in "${pids_dir}"/*.pid; do
			role="$(basename "${file}" .pid)"
			pid=""
			if [[ -f "${file}" && -r "${file}" ]]; then
				raw_pid="$(<"${file}")"
				pid="${raw_pid//[[:space:]]/}"
			fi
			if [[ "${pid}" =~ ^[0-9]+$ ]]; then
				pid_obj="$(jq --arg role "${role}" --argjson pid "${pid}" '. + {($role): $pid}' <<<"${pid_obj}")"
				if kill -0 "${pid}" >/dev/null 2>&1; then
					alive_obj="$(jq --arg role "${role}" '. + {($role): true}' <<<"${alive_obj}")"
				else
					alive_obj="$(jq --arg role "${role}" '. + {($role): false}' <<<"${alive_obj}")"
				fi
			fi
		done
		shopt -u nullglob
	fi
	jq --null-input --argjson pids "${pid_obj}" --argjson alive "${alive_obj}" '{pids: $pids, alive: $alive}'
}

mux_observe() {
	local ws_title prefix state_file recorded_ws_id="" server_alive="false" tree_json='{"windows":[]}' pid_meta pids_json alive_json
	ws_title="$(_cmux_ws_title)"
	prefix="$(_cmux_pane_prefix)"
	state_file="$(_cmux_state_file)"
	if [[ -f "${state_file}" ]]; then
		recorded_ws_id="$(jq --raw-output '.workspace_id // ""' "${state_file}" 2>/dev/null || true)"
	fi
	if command -v cmux >/dev/null 2>&1 && cmux ping >/dev/null 2>&1; then
		server_alive="true"
		tree_json="$(cmux tree --all --json 2>/dev/null || printf '{"windows":[]}')"
	fi
	pid_meta="$(_cmux_pids_json)"
	pids_json="$(jq '.pids' <<<"${pid_meta}")"
	alive_json="$(jq '.alive' <<<"${pid_meta}")"

	jq --sort-keys \
		--arg ws_title "${ws_title}" \
		--arg run_id "${OPT_RUN_ID}" \
		--arg prefix "${prefix}" \
		--arg recorded_ws_id "${recorded_ws_id}" \
		--argjson server_alive "${server_alive}" \
		--argjson pids "${pids_json}" \
		--argjson alive "${alive_json}" \
		--from-file "${LIB_DIR}/cmux_observe.jq" <<<"${tree_json}"
}

mux_ensure_session() {
	mux_require_bin
	local ws_title ws_desc state_file obs session_exists tree_json ws_id init_surf
	if ! cmux ping >/dev/null 2>&1; then
		printf 'error: cmux server is not reachable (cmux ping failed)\n' >&2
		return 1
	fi
	ws_title="$(_cmux_ws_title)"
	ws_desc="$(_cmux_ws_desc)"
	state_file="$(_cmux_state_file)"

	obs="$(mux_observe)"
	session_exists="$(jq --raw-output '.session_exists' <<<"${obs}")"
	if [[ "${session_exists}" == "true" ]]; then
		return 0
	fi

	local cat_bin
	cat_bin="$(command -v cat)"
	cmux --id-format uuids new-workspace \
		--name "${ws_title}" \
		--description "${ws_desc}" \
		--cwd "${RUN_DIR}" \
		--command "${cat_bin}" \
		--focus false >/dev/null

	local attempt=0
	while [[ ${attempt} -lt 20 ]]; do
		tree_json="$(cmux tree --all --json)"
		ws_id="$(jq --raw-output --arg title "${ws_title}" --arg desc "${ws_desc}" \
			'[.windows[].workspaces[] | select(.title == $title and .description == $desc) | .id][0] // ""' \
			<<<"${tree_json}")"
		if [[ -n "${ws_id}" ]]; then
			init_surf="$(jq --raw-output --arg id "${ws_id}" \
				'[.windows[].workspaces[] | select(.id == $id) | .panes[0].surfaces[0].ref][0] // ""' \
				<<<"${tree_json}")"
			jq --null-input \
				--arg workspace_id "${ws_id}" \
				--arg initial_surface_ref "${init_surf}" \
				'{workspace_id: $workspace_id, initial_surface_ref: $initial_surface_ref, roles: {}}' \
				>"${state_file}"
			return 0
		fi
		sleep 0.1
		attempt=$((attempt + 1))
	done

	printf 'error: timed out waiting for newly created cmux workspace %s\n' "${ws_title}" >&2
	return 3
}

_cmux_shell_quote_cmd() {
	jq --raw-output --null-input '$ARGS.positional | map(@sh) | join(" ")' --args "$@"
}

mux_ensure_pane() {
	local role="$1"
	if [[ -z "$2" ]]; then
		printf 'error: work_dir is required for mux_ensure_pane\n' >&2
		return 1
	fi
	shift 2
	local state_file obs existing_json existing_alive existing_surf expected_title ws_id init_surf shell_cmd tree_json known_surfs new_surf

	state_file="$(_cmux_state_file)"
	expected_title="$(_cmux_pane_title "${role}")"
	obs="$(mux_observe)"
	ws_id="$(jq --raw-output '.workspace_id // ""' "${state_file}")"
	if [[ -z "${ws_id}" ]]; then
		printf 'error: cmux workspace_id missing in %s\n' "${state_file}" >&2
		return 1
	fi

	shell_cmd="$(_cmux_shell_quote_cmd "$@")"
	existing_json="$(jq --arg role "${role}" '.panes[] | select(.role == $role)' <<<"${obs}" || true)"
	if [[ -n "${existing_json}" ]]; then
		existing_alive="$(jq --raw-output '.alive' <<<"${existing_json}")"
		if [[ "${existing_alive}" == "true" ]]; then
			return 0
		fi
		existing_surf="$(jq --raw-output '.pane_id' <<<"${existing_json}")"
		cmux rename-tab --workspace "${ws_id}" --surface "${existing_surf}" --title "${expected_title}" >/dev/null
		cmux respawn-pane --workspace "${ws_id}" --surface "${existing_surf}" --command "${shell_cmd}" >/dev/null
		jq --arg role "${role}" --arg surf "${existing_surf}" \
			'.roles[$role] = $surf' "${state_file}" >"${state_file}.tmp"
		mv --force "${state_file}.tmp" "${state_file}"
		return 0
	fi

	init_surf="$(jq --raw-output '.initial_surface_ref // ""' "${state_file}")"

	if [[ -n "${init_surf}" ]]; then
		cmux rename-tab --workspace "${ws_id}" --surface "${init_surf}" --title "${expected_title}" >/dev/null
		cmux respawn-pane --workspace "${ws_id}" --surface "${init_surf}" --command "${shell_cmd}" >/dev/null
		jq --arg role "${role}" --arg surf "${init_surf}" \
			'.initial_surface_ref = "" | .roles[$role] = $surf' "${state_file}" >"${state_file}.tmp"
		mv --force "${state_file}.tmp" "${state_file}"
		return 0
	fi

	known_surfs="$(jq --compact-output '[.roles[]]' "${state_file}")"
	cmux new-pane --type terminal --direction right --workspace "${ws_id}" --focus false --command "${shell_cmd}" >/dev/null

	local attempt=0
	while [[ ${attempt} -lt 20 ]]; do
		tree_json="$(cmux tree --all --json)"
		new_surf="$(jq --raw-output --arg id "${ws_id}" --argjson known "${known_surfs}" \
			'[.windows[].workspaces[] | select(.id == $id) | .panes[].surfaces[].ref | select(. as $r | ($known | index($r)) == null)][0] // ""' \
			<<<"${tree_json}")"
		if [[ -n "${new_surf}" ]]; then
			cmux rename-tab --workspace "${ws_id}" --surface "${new_surf}" --title "${expected_title}" >/dev/null
			jq --arg role "${role}" --arg surf "${new_surf}" \
				'.roles[$role] = $surf' "${state_file}" >"${state_file}.tmp"
			mv --force "${state_file}.tmp" "${state_file}"
			return 0
		fi
		sleep 0.1
		attempt=$((attempt + 1))
	done

	printf 'error: timed out discovering newly created cmux surface for role %s in workspace %s\n' "${role}" "${ws_id}" >&2
	return 3
}

_cmux_target_for_role() {
	local role="$1"
	local obs surf_ref ws_id
	obs="$(mux_observe)"
	ws_id="$(jq --raw-output '.target // ""' <<<"${obs}")"
	surf_ref="$(jq --raw-output --arg role "${role}" '.panes[] | select(.role == $role) | .pane_id' <<<"${obs}" | head --lines=1)"
	if [[ -z "${ws_id}" || -z "${surf_ref}" ]]; then
		printf 'error: cmux surface for role %s not found\n' "${role}" >&2
		return 1
	fi
	printf '%s\t%s' "${ws_id}" "${surf_ref}"
}

mux_send_line() {
	local role="$1"
	local text="$2"
	local target ws_id surf_ref
	target="$(_cmux_target_for_role "${role}")"
	ws_id="${target%%$'\t'*}"
	surf_ref="${target#*$'\t'}"
	if [[ -n "${text}" ]]; then
		cmux send --workspace "${ws_id}" --surface "${surf_ref}" --paste -- "${text}" >/dev/null
	fi
	cmux send-key --workspace "${ws_id}" --surface "${surf_ref}" enter >/dev/null
}

mux_send_key() {
	local role="$1"
	local key="$2"
	local target ws_id surf_ref cmux_key
	target="$(_cmux_target_for_role "${role}")"
	ws_id="${target%%$'\t'*}"
	surf_ref="${target#*$'\t'}"
	case "${key}" in
	Enter | enter)
		cmux_key="enter"
		;;
	Down | down)
		cmux_key="down"
		;;
	Up | up)
		cmux_key="up"
		;;
	Escape | escape)
		cmux_key="escape"
		;;
	*)
		cmux_key="${key}"
		;;
	esac
	cmux send-key --workspace "${ws_id}" --surface "${surf_ref}" "${cmux_key}" >/dev/null
}

mux_capture_screen() {
	local role="$1"
	local target ws_id surf_ref
	target="$(_cmux_target_for_role "${role}")"
	ws_id="${target%%$'\t'*}"
	surf_ref="${target#*$'\t'}"
	cmux read-screen --workspace "${ws_id}" --surface "${surf_ref}" --scrollback --lines 500
}

mux_teardown_run() {
	local ws_title state_file recorded_ws_id="" tree_json ws_id
	ws_title="$(_cmux_ws_title)"
	state_file="$(_cmux_state_file)"
	if [[ -f "${state_file}" ]]; then
		recorded_ws_id="$(jq --raw-output '.workspace_id // ""' "${state_file}" 2>/dev/null || true)"
	fi
	if ! command -v cmux >/dev/null 2>&1 || ! cmux ping >/dev/null 2>&1; then
		return 0
	fi
	tree_json="$(cmux tree --all --json 2>/dev/null || printf '{"windows":[]}')"
	while IFS= read -r ws_id; do
		if [[ -n "${ws_id}" ]]; then
			cmux close-workspace --workspace "${ws_id}" >/dev/null 2>&1 || true
		fi
	done < <(
		jq --raw-output \
			--arg title "${ws_title}" \
			--arg run_id "${OPT_RUN_ID}" \
			--arg recorded_ws_id "${recorded_ws_id}" \
			--from-file "${LIB_DIR}/cmux_teardown_workspaces.jq" \
			<<<"${tree_json}"
	)
}
