#!/usr/bin/env bash
# Declarative reconciliation engine and command handlers for agentelegraph-mux-e2e.

# shellcheck disable=SC2034
EXIT_OK=0
EXIT_FAIL=1
EXIT_USAGE=2
EXIT_TIMEOUT=3

log_info() {
	local msg="$1"
	if [[ "${OPT_JSON}" == "true" ]]; then
		printf '[%s] %s\n' "${OPT_RUN_ID}" "${msg}" >&2
	else
		printf '%s\n' "${msg}"
	fi
}

log_err() {
	local msg="$1"
	printf 'error: %s\n' "${msg}" >&2
}

realpath_portable() {
	python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1"
}

shell_quote_one() {
	jq --raw-output --null-input --arg v "$1" '$v | @sh'
}

deadline_from_now() {
	local seconds="$1"
	local now
	now="$(date +%s)"
	printf '%s' "$((now + seconds))"
}

deadline_expired() {
	local deadline="$1"
	local now
	now="$(date +%s)"
	[[ "${now}" -ge "${deadline}" ]]
}

resolve_broker_bin_optional() {
	if [[ -n "${OPT_BROKER_BIN}" ]]; then
		if [[ "${OPT_BROKER_BIN}" == */* ]]; then
			if [[ -x "${OPT_BROKER_BIN}" ]]; then
				realpath_portable "${OPT_BROKER_BIN}"
				return 0
			fi
			log_err "--broker-bin is not executable: ${OPT_BROKER_BIN}"
			return "${EXIT_FAIL}"
		fi
		local found
		found="$(command -v "${OPT_BROKER_BIN}" 2>/dev/null || true)"
		if [[ -n "${found}" && -x "${found}" ]]; then
			realpath_portable "${found}"
			return 0
		fi
		log_err "--broker-bin not found on PATH: ${OPT_BROKER_BIN}"
		return "${EXIT_FAIL}"
	fi

	local default_found
	default_found="$(command -v agentelegraph 2>/dev/null || true)"
	if [[ -n "${default_found}" && -x "${default_found}" ]]; then
		realpath_portable "${default_found}"
	else
		printf 'agentelegraph'
	fi
}

require_broker_bin_ready() {
	if [[ "${RESOLVED_BROKER_BIN}" == "agentelegraph" ]]; then
		local found
		found="$(command -v agentelegraph 2>/dev/null || true)"
		if [[ -z "${found}" || ! -x "${found}" ]]; then
			log_err "agentelegraph binary not found on PATH (pass --broker-bin <path>)"
			return "${EXIT_FAIL}"
		fi
		RESOLVED_BROKER_BIN="$(realpath_portable "${found}")"
	elif [[ ! -x "${RESOLVED_BROKER_BIN}" ]]; then
		log_err "broker binary is not executable: ${RESOLVED_BROKER_BIN}"
		return "${EXIT_FAIL}"
	fi
}

canonical_live_harness() {
	local raw="$1"
	local lower
	lower="$(tr '[:upper:]' '[:lower:]' <<<"${raw}")"
	case "${lower}" in
	agy | antigravity | antigravity-cli)
		printf 'agy\tantigravity'
		;;
	claude | claude-code | claudecode)
		printf 'claude\tclaude-code'
		;;
	codex | codex-cli)
		printf 'codex\tcodex'
		;;
	opencode | open-code)
		printf 'opencode\topencode'
		;;
	*)
		return 1
		;;
	esac
}

role_slot_name() {
	local index="$1"
	case "${index}" in
	0) printf 'peer-alpha' ;;
	1) printf 'peer-beta' ;;
	2) printf 'peer-gamma' ;;
	3) printf 'peer-delta' ;;
	*) printf 'peer-%s' "$((index + 1))" ;;
	esac
}

build_peers_spec_json() {
	local raw_agents="$1"
	local peers_json="[]"
	local items=()
	local idx=0
	local item lower role pair harness vendor

	IFS=',' read -r -a items <<<"${raw_agents}"
	if [[ "${#items[@]}" -lt 2 ]]; then
		log_err "--agents must specify at least 2 peers (got: ${raw_agents})"
		return "${EXIT_USAGE}"
	fi

	for item in "${items[@]}"; do
		item="${item#"${item%%[![:space:]]*}"}"
		item="${item%"${item##*[![:space:]]}"}"
		if [[ -z "${item}" ]]; then
			log_err "--agents contains an empty entry: ${raw_agents}"
			return "${EXIT_USAGE}"
		fi

		if [[ "${OPT_SCENARIO}" == "mock" ]]; then
			lower="$(tr '[:upper:]' '[:lower:]' <<<"${item}")"
			if [[ ! "${lower}" =~ ^[a-z0-9][a-z0-9-]{0,31}$ ]]; then
				log_err "invalid mock peer name '${item}' (allowed: [a-z0-9-])"
				return "${EXIT_USAGE}"
			fi
			if [[ "${lower}" == peer-* ]]; then
				role="${lower}"
			else
				role="peer-${lower}"
			fi
			harness="mock"
			vendor="mock"
		else
			if ! pair="$(canonical_live_harness "${item}")"; then
				log_err "unsupported live agent '${item}' (expected: agy, claude, codex, opencode)"
				return "${EXIT_USAGE}"
			fi
			harness="${pair%%$'\t'*}"
			vendor="${pair#*$'\t'}"
			role="$(role_slot_name "${idx}")"
		fi

		if jq --exit-status --arg role "${role}" '.[] | select(.role == $role)' <<<"${peers_json}" >/dev/null 2>&1; then
			log_err "duplicate peer role '${role}' derived from --agents=${raw_agents}"
			return "${EXIT_USAGE}"
		fi

		peers_json="$(jq \
			--arg role "${role}" \
			--arg harness "${harness}" \
			--arg vendor "${vendor}" \
			'. + [{role: $role, harness: $harness, vendor: $vendor}]' <<<"${peers_json}")"
		idx=$((idx + 1))
	done

	printf '%s' "${peers_json}"
}

compute_desired_spec() {
	local peers_json
	peers_json="$(build_peers_spec_json "${OPT_AGENTS}")"

	jq --null-input --sort-keys \
		--arg run_id "${OPT_RUN_ID}" \
		--arg prefix "agentelegraph-e2e-${OPT_RUN_ID}" \
		--arg backend "${OPT_BACKEND}" \
		--arg scenario "${OPT_SCENARIO}" \
		--arg run_dir "${RUN_DIR}" \
		--argjson timeout_seconds "${OPT_TIMEOUT_SECONDS}" \
		--arg broker_bin "${RESOLVED_BROKER_BIN}" \
		--argjson peers "${peers_json}" \
		--from-file "${LIB_DIR}/desired_spec.jq"
}

load_mux_backend() {
	case "${OPT_BACKEND}" in
	tmux)
		# shellcheck disable=SC1091
		source "${LIB_DIR}/mux_tmux.sh"
		;;
	cmux)
		# shellcheck disable=SC1091
		source "${LIB_DIR}/mux_cmux.sh"
		;;
	*)
		log_err "unsupported backend: ${OPT_BACKEND}"
		return "${EXIT_USAGE}"
		;;
	esac
	mux_init
}

resolve_ps_bin() {
	if command -v ps >/dev/null 2>&1; then
		command -v ps
	elif [[ -x /bin/ps ]]; then
		printf '/bin/ps'
	elif [[ -x /usr/bin/ps ]]; then
		printf '/usr/bin/ps'
	fi
}

read_pid_state_json() {
	local pid_file="$1"
	local pid="" raw_pid="" alive="false" matches_run="false" cmdline="" ps_bin=""
	if [[ -f "${pid_file}" && -r "${pid_file}" ]]; then
		raw_pid="$(<"${pid_file}")"
		pid="${raw_pid//[[:space:]]/}"
	fi
	if [[ "${pid}" =~ ^[0-9]+$ ]]; then
		if kill -0 "${pid}" 2>/dev/null; then
			alive="true"
		fi
		ps_bin="$(resolve_ps_bin)"
		if [[ -n "${ps_bin}" ]]; then
			cmdline="$("${ps_bin}" -o command= -p "${pid}" 2>/dev/null || true)"
		fi
		if [[ "${cmdline}" == *"agentelegraph-e2e-${OPT_RUN_ID}"* ]]; then
			matches_run="true"
		fi
	else
		pid=""
	fi
	jq --null-input \
		--arg pid "${pid}" \
		--argjson alive "${alive}" \
		--argjson matches_run "${matches_run}" \
		--arg command "${cmdline}" \
		'{
      pid: (if $pid == "" then null else ($pid | tonumber) end),
      alive: $alive,
      matches_run: $matches_run,
      command: (if $command == "" then null else $command end)
    }'
}

read_broker_port() {
	local port_file="${RUN_DIR}/broker.port"
	local port="" raw_port=""
	if [[ -f "${port_file}" && -r "${port_file}" ]]; then
		raw_port="$(<"${port_file}")"
		port="${raw_port//[[:space:]]/}"
	fi
	if [[ "${port}" =~ ^[0-9]+$ ]]; then
		printf '%s' "${port}"
	fi
}

query_sqlite_summary_json() {
	local db_path="${RUN_DIR}/broker.sqlite3"
	local sessions_json="[]" counts_json='{"pending":0,"delivered":0,"revoked":0}'
	if [[ -f "${db_path}" ]] && command -v sqlite3 >/dev/null 2>&1; then
		local raw_sessions raw_counts
		raw_sessions="$(sqlite3 -readonly -json -noinit "${db_path}" \
			"SELECT session_id, vendor, workspace, registered_at_ms, last_seen_at_ms FROM sessions ORDER BY session_id ASC;" 2>/dev/null || true)"
		if [[ -n "${raw_sessions}" ]]; then
			sessions_json="${raw_sessions}"
		fi
		raw_counts="$(sqlite3 -readonly -json -noinit "${db_path}" \
			"SELECT delivery_state, COUNT(*) AS count FROM messages GROUP BY delivery_state;" 2>/dev/null || true)"
		if [[ -n "${raw_counts}" ]]; then
			counts_json="$(jq --sort-keys '
        reduce .[] as $row ({"pending":0,"delivered":0,"revoked":0}; .[$row.delivery_state] = $row.count)
      ' <<<"${raw_counts}")"
		fi
	fi
	jq --null-input \
		--argjson sessions "${sessions_json}" \
		--argjson message_counts "${counts_json}" \
		'{sessions: $sessions, message_counts: $message_counts}'
}

observe_state() {
	local desired_json="$1"
	local run_dir_exists="false" db_exists="false" broker_launcher_exists="false"
	local port="" mux_json broker_pid_json healthz_ok="false" healthz_json="null" sessions_http="[]"
	local sqlite_json peers_obs="[]"

	[[ -d "${RUN_DIR}" ]] && run_dir_exists="true"
	[[ -f "${RUN_DIR}/broker.sqlite3" ]] && db_exists="true"
	[[ -L "${RUN_DIR}/bin/agentelegraph-e2e-${OPT_RUN_ID}-broker" || -x "${RUN_DIR}/bin/agentelegraph-e2e-${OPT_RUN_ID}-broker" ]] && broker_launcher_exists="true"
	port="$(read_broker_port)"

	local workspace_json
	workspace_json="$(jq --null-input \
		--argjson run_dir_exists "${run_dir_exists}" \
		--argjson db_exists "${db_exists}" \
		--argjson broker_launcher_exists "${broker_launcher_exists}" \
		--arg port "${port}" \
		'{
      run_dir_exists: $run_dir_exists,
      db_exists: $db_exists,
      broker_launcher_exists: $broker_launcher_exists,
      broker_port: (if $port == "" then null else ($port | tonumber) end)
    }')"

	mux_json="$(mux_observe)"
	broker_pid_json="$(read_pid_state_json "${RUN_DIR}/pids/broker.pid")"

	if [[ -n "${port}" ]]; then
		local raw_health raw_sessions
		raw_health="$(curl --noproxy '*' --silent --show-error --fail --max-time 2 "http://127.0.0.1:${port}/healthz" 2>/dev/null || true)"
		if [[ -n "${raw_health}" ]] && jq --exit-status '.status == "ok"' <<<"${raw_health}" >/dev/null 2>&1; then
			healthz_ok="true"
			healthz_json="${raw_health}"
			raw_sessions="$(curl --noproxy '*' --silent --show-error --fail --max-time 2 "http://127.0.0.1:${port}/sessions" 2>/dev/null || true)"
			if [[ -n "${raw_sessions}" ]]; then
				sessions_http="$(jq '.sessions // []' <<<"${raw_sessions}" 2>/dev/null || printf '[]')"
			fi
		fi
	fi

	local broker_json
	broker_json="$(jq --null-input \
		--argjson pid_state "${broker_pid_json}" \
		--argjson healthz_ok "${healthz_ok}" \
		--argjson healthz "${healthz_json}" \
		--argjson sessions "${sessions_http}" \
		'{
      pid: $pid_state.pid,
      pid_alive: $pid_state.alive,
      pid_matches_run: $pid_state.matches_run,
      command: $pid_state.command,
      healthz_ok: $healthz_ok,
      healthz: $healthz,
      sessions: $sessions
    }')"

	sqlite_json="$(query_sqlite_summary_json)"

	local peer_row
	while IFS= read -r peer_row; do
		local role session_id work_dir config_marker pid_file
		local work_dir_exists="false" config_ready="false"
		local pane_exists="false" pane_alive="false" reg_http="false" reg_sqlite="false" pid_state
		role="$(jq --raw-output '.role' <<<"${peer_row}")"
		session_id="$(jq --raw-output '.session_id' <<<"${peer_row}")"
		work_dir="$(jq --raw-output '.work_dir' <<<"${peer_row}")"
		config_marker="$(jq --raw-output '.config_marker' <<<"${peer_row}")"
		pid_file="$(jq --raw-output '.pid_file' <<<"${peer_row}")"

		[[ -d "${work_dir}" ]] && work_dir_exists="true"
		[[ -f "${config_marker}" ]] && config_ready="true"
		pid_state="$(read_pid_state_json "${pid_file}")"

		if jq --exit-status --arg role "${role}" '.panes[] | select(.role == $role)' <<<"${mux_json}" >/dev/null 2>&1; then
			pane_exists="true"
			if jq --exit-status --arg role "${role}" '.panes[] | select(.role == $role and .alive == true)' <<<"${mux_json}" >/dev/null 2>&1; then
				pane_alive="true"
			fi
		fi
		if jq --exit-status --arg sid "${session_id}" '.[] | select(.session_id == $sid)' <<<"${sessions_http}" >/dev/null 2>&1; then
			reg_http="true"
		fi
		if jq --exit-status --arg sid "${session_id}" '.sessions[] | select(.session_id == $sid)' <<<"${sqlite_json}" >/dev/null 2>&1; then
			reg_sqlite="true"
		fi

		peers_obs="$(jq \
			--arg role "${role}" \
			--arg session_id "${session_id}" \
			--argjson work_dir_exists "${work_dir_exists}" \
			--argjson config_ready "${config_ready}" \
			--argjson pane_exists "${pane_exists}" \
			--argjson pane_alive "${pane_alive}" \
			--argjson pid_state "${pid_state}" \
			--argjson reg_http "${reg_http}" \
			--argjson reg_sqlite "${reg_sqlite}" \
			'. + [{
        role: $role,
        session_id: $session_id,
        work_dir_exists: $work_dir_exists,
        config_ready: $config_ready,
        pane_exists: $pane_exists,
        pane_alive: $pane_alive,
        pid: $pid_state.pid,
        pid_alive: $pid_state.alive,
        pid_matches_run: $pid_state.matches_run,
        registered_in_http: $reg_http,
        registered_in_sqlite: $reg_sqlite
      }]' <<<"${peers_obs}")"
	done < <(jq --compact-output '.peers[]' <<<"${desired_json}")

	jq --null-input --sort-keys \
		--argjson desired "${desired_json}" \
		--argjson workspace "${workspace_json}" \
		--argjson mux "${mux_json}" \
		--argjson broker "${broker_json}" \
		--argjson sqlite "${sqlite_json}" \
		--argjson peers "${peers_obs}" \
		--from-file "${LIB_DIR}/observe_state.jq"
}

build_plan_json() {
	local desired_json="$1"
	local observed_json="$2"
	jq --null-input --sort-keys \
		--argjson desired "${desired_json}" \
		--argjson obs "${observed_json}" \
		--from-file "${LIB_DIR}/build_plan.jq"
}

render_plan_human() {
	local plan_json="$1"
	local converged total sat pend
	converged="$(jq --raw-output '.summary.converged' <<<"${plan_json}")"
	total="$(jq --raw-output '.summary.total_ops' <<<"${plan_json}")"
	sat="$(jq --raw-output '.summary.satisfied_ops' <<<"${plan_json}")"
	pend="$(jq --raw-output '.summary.pending_ops' <<<"${plan_json}")"

	printf 'Plan: agentelegraph-e2e (run-id: %s, backend: %s, scenario: %s)\n' \
		"${OPT_RUN_ID}" "${OPT_BACKEND}" "${OPT_SCENARIO}"
	printf 'Summary: total=%s satisfied=%s pending=%s converged=%s\n\n' \
		"${total}" "${sat}" "${pend}" "${converged}"

	local row id target kind status deps pre post summary
	while IFS= read -r row; do
		id="$(jq --raw-output '.id' <<<"${row}")"
		target="$(jq --raw-output '.target' <<<"${row}")"
		kind="$(jq --raw-output '.kind' <<<"${row}")"
		status="$(jq --raw-output '.status' <<<"${row}")"
		deps="$(jq --raw-output '.depends_on | join(", ")' <<<"${row}")"
		pre="$(jq --raw-output '.precondition' <<<"${row}")"
		post="$(jq --raw-output '.postcondition' <<<"${row}")"
		summary="$(jq --raw-output '.summary' <<<"${row}")"
		printf '  - [%s/%s] %s (%s)\n' "${status}" "${kind}" "${id}" "${target}"
		printf '      action:       %s\n' "${summary}"
		if [[ -n "${deps}" ]]; then
			printf '      depends_on:   %s\n' "${deps}"
		fi
		printf '      precondition: %s\n' "${pre}"
		printf '      postcondition:%s\n' " ${post}"
	done < <(jq --compact-output '.operations[]' <<<"${plan_json}")
}

render_observe_human() {
	local obs_json="$1"
	local port healthz_ok session_exists
	port="$(jq --raw-output '.workspace.broker_port // "none"' <<<"${obs_json}")"
	healthz_ok="$(jq --raw-output '.broker.healthz_ok' <<<"${obs_json}")"
	session_exists="$(jq --raw-output '.mux.session_exists' <<<"${obs_json}")"

	printf 'Observed: agentelegraph-e2e (run-id: %s, backend: %s, scenario: %s)\n' \
		"${OPT_RUN_ID}" "${OPT_BACKEND}" "${OPT_SCENARIO}"
	printf '  run_dir:    %s (exists=%s)\n' "${RUN_DIR}" "$(jq --raw-output '.workspace.run_dir_exists' <<<"${obs_json}")"
	printf '  mux:        %s (server_alive=%s, session_exists=%s)\n' \
		"$(jq --raw-output '.mux.target' <<<"${obs_json}")" \
		"$(jq --raw-output '.mux.server_alive' <<<"${obs_json}")" \
		"${session_exists}"
	printf '  broker:     port=%s healthz_ok=%s pid=%s alive=%s\n' \
		"${port}" \
		"${healthz_ok}" \
		"$(jq --raw-output '.broker.pid // "none"' <<<"${obs_json}")" \
		"$(jq --raw-output '.broker.pid_alive' <<<"${obs_json}")"

	local peer_row
	while IFS= read -r peer_row; do
		printf '  peer %-10s session=%s pane_alive=%s pid=%s http=%s sqlite=%s\n' \
			"$(jq --raw-output '.role' <<<"${peer_row}")" \
			"$(jq --raw-output '.session_id' <<<"${peer_row}")" \
			"$(jq --raw-output '.pane_alive' <<<"${peer_row}")" \
			"$(jq --raw-output '.pid // "none"' <<<"${peer_row}")" \
			"$(jq --raw-output '.registered_in_http' <<<"${peer_row}")" \
			"$(jq --raw-output '.registered_in_sqlite' <<<"${peer_row}")"
	done < <(jq --compact-output '.peers[]' <<<"${obs_json}")
}

op_ensure_workspace() {
	local desired_json="$1"
	local broker_work_dir broker_launcher port
	broker_work_dir="$(jq --raw-output '.broker.work_dir' <<<"${desired_json}")"
	broker_launcher="$(jq --raw-output '.broker.launcher_path' <<<"${desired_json}")"

	mkdir --parents \
		"${RUN_DIR}" \
		"${RUN_DIR}/bin" \
		"${RUN_DIR}/pids" \
		"${RUN_DIR}/logs" \
		"${RUN_DIR}/config" \
		"${broker_work_dir}"
	chmod u=rwx,go= "${RUN_DIR}"

	ln --symbolic --force "${RESOLVED_BROKER_BIN}" "${broker_launcher}"

	port="$(read_broker_port)"
	if [[ -z "${port}" ]]; then
		port="$(python3 "${LIB_DIR}/mcp_client.py" --pick-port)"
		printf '%s\n' "${port}" >"${RUN_DIR}/broker.port"
	fi
	printf '%s\n' "${desired_json}" >"${RUN_DIR}/desired.json"
}

op_ensure_mux_session() {
	mux_ensure_session
}

op_ensure_pane_broker() {
	local desired_json="$1"
	local port db_path work_dir launcher pid_file
	port="$(read_broker_port)"
	db_path="$(jq --raw-output '.db_path' <<<"${desired_json}")"
	work_dir="$(jq --raw-output '.broker.work_dir' <<<"${desired_json}")"
	launcher="$(jq --raw-output '.broker.launcher_path' <<<"${desired_json}")"
	pid_file="$(jq --raw-output '.broker.pid_file' <<<"${desired_json}")"

	mux_ensure_pane "broker" "${work_dir}" \
		bash "${LIB_DIR}/role_launcher.sh" \
		--pid-file "${pid_file}" \
		--work-dir "${work_dir}" \
		-- \
		"${launcher}" serve \
		--host 127.0.0.1 \
		--port "${port}" \
		--db-path "${db_path}" \
		--log-level info || return $?

	local deadline pid="" raw_pid=""
	deadline="$(deadline_from_now "${OPT_TIMEOUT_SECONDS}")"
	while true; do
		if [[ -s "${pid_file}" && -r "${pid_file}" ]]; then
			raw_pid="$(<"${pid_file}")"
			pid="${raw_pid//[[:space:]]/}"
			if [[ "${pid}" =~ ^[0-9]+$ ]] && kill -0 "${pid}" 2>/dev/null; then
				return 0
			fi
		fi
		if deadline_expired "${deadline}"; then
			log_err "timed out waiting for broker PID file ${pid_file}"
			return "${EXIT_TIMEOUT}"
		fi
		sleep 0.05
	done
}

op_ensure_broker_ready() {
	local port deadline obs_health db_path mux_obs
	port="$(read_broker_port)"
	db_path="${RUN_DIR}/broker.sqlite3"
	deadline="$(deadline_from_now "${OPT_TIMEOUT_SECONDS}")"

	while true; do
		obs_health="$(curl --noproxy '*' --silent --show-error --fail --max-time 2 "http://127.0.0.1:${port}/healthz" 2>/dev/null || true)"
		if [[ -n "${obs_health}" ]] && jq --exit-status '.status == "ok"' <<<"${obs_health}" >/dev/null 2>&1 && [[ -f "${db_path}" ]]; then
			return 0
		fi
		mux_obs="$(mux_observe 2>/dev/null || true)"
		if [[ -n "${mux_obs}" ]] && jq --exit-status '.panes[] | select(.role == "broker" and .alive == false)' <<<"${mux_obs}" >/dev/null 2>&1; then
			log_err "broker pane exited unexpectedly before becoming healthy"
			mux_capture_screen "broker" >&2 || true
			return "${EXIT_FAIL}"
		fi
		if deadline_expired "${deadline}"; then
			log_err "timed out waiting for broker /healthz on 127.0.0.1:${port}"
			mux_capture_screen "broker" >&2 || true
			return "${EXIT_TIMEOUT}"
		fi
		sleep 0.2
	done
}

rewrite_hooks_json_with_broker() {
	local src_json="$1"
	local dst_json="$2"
	local quoted_bin
	quoted_bin="$(shell_quote_one "${RESOLVED_BROKER_BIN}")"
	jq \
		--arg prefix "${quoted_bin} hook" \
		--from-file "${LIB_DIR}/rewrite_hooks.jq" \
		"${src_json}" >"${dst_json}"
}

op_ensure_config_peer() {
	local peer_json="$1"
	local role harness session_id work_dir config_marker port mcp_url
	role="$(jq --raw-output '.role' <<<"${peer_json}")"
	harness="$(jq --raw-output '.harness' <<<"${peer_json}")"
	session_id="$(jq --raw-output '.session_id' <<<"${peer_json}")"
	work_dir="$(jq --raw-output '.work_dir' <<<"${peer_json}")"
	config_marker="$(jq --raw-output '.config_marker' <<<"${peer_json}")"
	port="$(read_broker_port)"
	mcp_url="http://127.0.0.1:${port}/mcp"

	mkdir --parents "${work_dir}"
	if [[ ! -d "${work_dir}/.git" ]]; then
		git -C "${work_dir}" init --quiet
	fi

	if [[ "${OPT_SCENARIO}" == "live" ]]; then
		local skill_src="${ASSETS_DIR}/skills/agentelegraph/SKILL.md"
		case "${harness}" in
		agy)
			local pdir="${work_dir}/.agents/plugins/agentelegraph-e2e"
			mkdir --parents "${pdir}/skills/agentelegraph"
			jq --null-input --arg name "agentelegraph-e2e" --arg version "0.1.0" \
				'{name: $name, version: $version}' >"${pdir}/plugin.json"
			jq --arg url "${mcp_url}" '.mcpServers.broker.url = $url' \
				"${ASSETS_DIR}/plugins/antigravity/mcp_config.json" >"${pdir}/mcp_config.json"
			rewrite_hooks_json_with_broker \
				"${ASSETS_DIR}/plugins/antigravity/hooks.json" \
				"${pdir}/hooks.json"
			cp --force "${skill_src}" "${pdir}/skills/agentelegraph/SKILL.md"
			;;
		claude)
			local cdir="${RUN_DIR}/plugins/claude-${role}"
			mkdir --parents "${cdir}/.claude-plugin" "${cdir}/hooks" "${cdir}/skills/agentelegraph" "${RUN_DIR}/xdg-state-${role}"
			chmod u=rwx,go= "${RUN_DIR}/xdg-state-${role}"
			jq --null-input --arg url "${mcp_url}" \
				'{mcpServers: {agentelegraph: {type: "http", url: $url}}}' \
				>"${RUN_DIR}/config/claude-mcp-${role}.json"
			cp --force "${ASSETS_DIR}/plugins/claude/.claude-plugin/plugin.json" "${cdir}/.claude-plugin/plugin.json"
			rewrite_hooks_json_with_broker \
				"${ASSETS_DIR}/plugins/claude/hooks/hooks.json" \
				"${cdir}/hooks/hooks.json"
			cp --force "${skill_src}" "${cdir}/skills/agentelegraph/SKILL.md"
			;;
		codex)
			local xdir="${work_dir}/.codex/plugins/agentelegraph-e2e"
			mkdir --parents "${xdir}/.codex-plugin" "${xdir}/skills/agentelegraph"
			cp --force "${ASSETS_DIR}/plugins/codex/.codex-plugin/plugin.json" "${xdir}/.codex-plugin/plugin.json"
			jq --arg url "${mcp_url}" '.mcpServers.agentelegraph.url = $url' \
				"${ASSETS_DIR}/plugins/codex/.mcp.json" >"${xdir}/.mcp.json"
			cp --force "${skill_src}" "${xdir}/skills/agentelegraph/SKILL.md"
			;;
		opencode)
			local odir="${work_dir}/.opencode"
			mkdir --parents "${odir}/plugins" "${odir}/skills/agentelegraph"
			cp --force "${ASSETS_DIR}/plugins/opencode/agentelegraph.ts" "${odir}/plugins/agentelegraph.ts"
			cp --force "${skill_src}" "${odir}/skills/agentelegraph/SKILL.md"
			jq --null-input --arg url "${mcp_url}" \
				'{mcp: {agentelegraph: {type: "remote", url: $url, enabled: true}}}' \
				>"${RUN_DIR}/config/opencode-${role}.json"
			;;
		esac
	fi

	jq --null-input \
		--arg role "${role}" \
		--arg harness "${harness}" \
		--arg session_id "${session_id}" \
		--arg mcp_url "${mcp_url}" \
		--arg work_dir "${work_dir}" \
		'{role: $role, harness: $harness, session_id: $session_id, mcp_url: $mcp_url, work_dir: $work_dir}' \
		>"${config_marker}"
}

op_ensure_pane_peer() {
	local peer_json="$1"
	local role harness vendor session_id work_dir launcher pid_file port mcp_url
	role="$(jq --raw-output '.role' <<<"${peer_json}")"
	harness="$(jq --raw-output '.harness' <<<"${peer_json}")"
	vendor="$(jq --raw-output '.vendor' <<<"${peer_json}")"
	session_id="$(jq --raw-output '.session_id' <<<"${peer_json}")"
	work_dir="$(jq --raw-output '.work_dir' <<<"${peer_json}")"
	launcher="$(jq --raw-output '.launcher_path' <<<"${peer_json}")"
	pid_file="$(jq --raw-output '.pid_file' <<<"${peer_json}")"
	port="$(read_broker_port)"
	mcp_url="http://127.0.0.1:${port}/mcp"

	if [[ "${OPT_SCENARIO}" == "mock" ]]; then
		ln --symbolic --force "${LIB_DIR}/mock_peer.py" "${launcher}"
		mux_ensure_pane "${role}" "${work_dir}" \
			bash "${LIB_DIR}/role_launcher.sh" \
			--pid-file "${pid_file}" \
			--work-dir "${work_dir}" \
			--env "AGENTELEGRAPH_E2E_PID_FILE=${pid_file}" \
			-- \
			python3 "${launcher}" \
			--run-id "${OPT_RUN_ID}" \
			--role "${role}" \
			--session-id "${session_id}" \
			--vendor "${vendor}" \
			--workspace "${work_dir}" \
			--mcp-url "${mcp_url}"
	else
		local harness_bin
		harness_bin="$(command -v "${harness}" 2>/dev/null || true)"
		if [[ -z "${harness_bin}" ]]; then
			log_err "live harness CLI '${harness}' not found on PATH"
			return "${EXIT_FAIL}"
		fi
		case "${harness}" in
		agy)
			mux_ensure_pane "${role}" "${work_dir}" \
				bash "${LIB_DIR}/role_launcher.sh" \
				--pid-file "${pid_file}" \
				--work-dir "${work_dir}" \
				-- \
				"${RESOLVED_BROKER_BIN}" launch agy \
				--bin "${harness_bin}" \
				--name "${session_id}" \
				--mode listen \
				--port "${port}" \
				--check-broker \
				-- \
				--dangerously-skip-permissions \
				--log-file "${RUN_DIR}/logs/agy-${role}.log"
			;;
		claude)
			mux_ensure_pane "${role}" "${work_dir}" \
				bash "${LIB_DIR}/role_launcher.sh" \
				--pid-file "${pid_file}" \
				--work-dir "${work_dir}" \
				--env "XDG_STATE_HOME=${RUN_DIR}/xdg-state-${role}" \
				--env "AGENTELEGRAPH_URL=${mcp_url}" \
				-- \
				"${RESOLVED_BROKER_BIN}" launch claude \
				--bin "${harness_bin}" \
				--name "${session_id}" \
				--mode listen \
				--port "${port}" \
				--check-broker \
				-- \
				--mcp-config "${RUN_DIR}/config/claude-mcp-${role}.json" \
				--strict-mcp-config \
				--plugin-dir "${RUN_DIR}/plugins/claude-${role}" \
				--setting-sources project,local \
				--dangerously-skip-permissions
			;;
		codex)
			mux_ensure_pane "${role}" "${work_dir}" \
				bash "${LIB_DIR}/role_launcher.sh" \
				--pid-file "${pid_file}" \
				--work-dir "${work_dir}" \
				-- \
				"${RESOLVED_BROKER_BIN}" launch codex \
				--bin "${harness_bin}" \
				--name "${session_id}" \
				--mode listen \
				--port "${port}" \
				--check-broker \
				-- \
				--no-alt-screen \
				--dangerously-bypass-approvals-and-sandbox \
				-C "${work_dir}" \
				-c "mcp_servers.agentelegraph.url=\"${mcp_url}\""
			;;
		opencode)
			local oc_content
			oc_content="$(jq --compact-output '.' "${RUN_DIR}/config/opencode-${role}.json")"
			mux_ensure_pane "${role}" "${work_dir}" \
				bash "${LIB_DIR}/role_launcher.sh" \
				--pid-file "${pid_file}" \
				--work-dir "${work_dir}" \
				--env "OPENCODE_CONFIG_CONTENT=${oc_content}" \
				--env "AGENTELEGRAPH_URL=${mcp_url}" \
				-- \
				"${RESOLVED_BROKER_BIN}" launch opencode \
				--bin "${harness_bin}" \
				--name "${session_id}" \
				--mode listen \
				--port "${port}" \
				--check-broker \
				-- \
				--standalone \
				--auto
			;;
		esac
	fi

	# Bounded wait for peer registration (and interactive ready marker in mock mode).
	local deadline screen handled_trust="false" handled_bypass="false" agy_retry_sent="false" obs_sessions db_path mux_obs
	deadline="$(deadline_from_now "${OPT_TIMEOUT_SECONDS}")"
	db_path="${RUN_DIR}/broker.sqlite3"
	while true; do
		mux_obs="$(mux_observe 2>/dev/null || true)"
		if [[ -n "${mux_obs}" ]] && jq --exit-status --arg role "${role}" '.panes[] | select(.role == $role and .alive == false)' <<<"${mux_obs}" >/dev/null 2>&1; then
			log_err "peer pane ${role} (${session_id}) exited unexpectedly"
			mux_capture_screen "${role}" >&2 || true
			return "${EXIT_FAIL}"
		fi

		if [[ "${OPT_SCENARIO}" == "live" ]]; then
			screen="$(mux_capture_screen "${role}" 2>/dev/null || true)"
			if [[ "${handled_trust}" == "false" ]] && grep --quiet --extended-regexp 'trust this folder|Yes, proceed|trust the contents of this project' <<<"${screen}"; then
				if grep --quiet --extended-regexp '(❯|>)[[:space:]]*([0-9]+\.[[:space:]]*)?No, exit' <<<"${screen}"; then
					mux_send_key "${role}" "down"
					sleep 0.15
					mux_send_key "${role}" "enter"
					handled_trust="true"
					sleep 0.5
				elif grep --quiet --extended-regexp '(❯|>)[[:space:]]*([0-9]+\.[[:space:]]*)?Yes' <<<"${screen}" || grep --quiet --fixed-strings 'Yes, proceed' <<<"${screen}"; then
					mux_send_key "${role}" "enter"
					handled_trust="true"
					sleep 0.5
				fi
			elif [[ "${handled_bypass}" == "false" ]] && grep --quiet --extended-regexp 'Bypass Permissions mode|Yes, I accept' <<<"${screen}"; then
				if grep --quiet --extended-regexp '(❯|>)[[:space:]]*([0-9]+\.[[:space:]]*)?No, exit' <<<"${screen}"; then
					mux_send_key "${role}" "down"
					sleep 0.15
					mux_send_key "${role}" "enter"
					handled_bypass="true"
					sleep 0.5
				elif grep --quiet --extended-regexp '(❯|>)[[:space:]]*([0-9]+\.[[:space:]]*)?Yes' <<<"${screen}"; then
					mux_send_key "${role}" "enter"
					handled_bypass="true"
					sleep 0.5
				fi
			elif [[ "${harness}" == "agy" && "${agy_retry_sent}" == "false" ]] &&
				grep --quiet --fixed-strings 'Auto mode:' <<<"${screen}" &&
				grep --quiet --extended-regexp 'Thought for [0-9]' <<<"${screen}"; then
				log_info "[apply] retrying agy registration in ${role} after startup MCP initialization"
				sleep 1
				mux_send_line "${role}" "Check your MCP tools now and register with the agentelegraph broker as \"${session_id}\" in listen mode."
				agy_retry_sent="true"
				sleep 0.5
			fi
		fi

		obs_sessions="$(curl --noproxy '*' --silent --show-error --fail --max-time 2 "http://127.0.0.1:${port}/sessions" 2>/dev/null || true)"
		if [[ -s "${pid_file}" && -n "${obs_sessions}" ]] && jq --exit-status --arg sid "${session_id}" '.sessions[] | select(.session_id == $sid)' <<<"${obs_sessions}" >/dev/null 2>&1; then
			local sql_count
			sql_count="$(sqlite3 -readonly -noinit "${db_path}" "SELECT COUNT(*) FROM sessions WHERE session_id = '${session_id}';" 2>/dev/null || printf '0')"
			if [[ "${sql_count}" -ge 1 ]]; then
				if [[ "${OPT_SCENARIO}" == "mock" ]]; then
					screen="$(mux_capture_screen "${role}" 2>/dev/null || true)"
					if grep --quiet --fixed-strings "[READY] ${session_id}" <<<"${screen}"; then
						return 0
					fi
				else
					return 0
				fi
			fi
		fi

		if deadline_expired "${deadline}"; then
			log_err "timed out waiting for peer ${session_id} (${role}) to become ready and registered"
			mux_capture_screen "${role}" >&2 || true
			return "${EXIT_TIMEOUT}"
		fi
		sleep 0.25
	done
}

cmd_observe() {
	local desired obs
	desired="$(compute_desired_spec)"
	obs="$(observe_state "${desired}")"
	if [[ "${OPT_JSON}" == "true" ]]; then
		printf '%s\n' "${obs}"
	else
		render_observe_human "${obs}"
	fi
}

cmd_plan() {
	local desired obs plan
	desired="$(compute_desired_spec)"
	obs="$(observe_state "${desired}")"
	plan="$(build_plan_json "${desired}" "${obs}")"
	if [[ "${OPT_JSON}" == "true" ]]; then
		printf '%s\n' "${plan}"
	else
		render_plan_human "${plan}"
	fi
}

cmd_apply() {
	require_broker_bin_ready || return $?

	if [[ "${OPT_DRY_RUN}" == "true" ]]; then
		cmd_plan || return $?
		return 0
	fi

	mux_require_bin || return $?

	if [[ "${OPT_SCENARIO}" == "live" ]]; then
		local h
		while IFS= read -r h; do
			if ! command -v "${h}" >/dev/null 2>&1; then
				log_err "live harness CLI '${h}' not found on PATH"
				return "${EXIT_FAIL}"
			fi
		done < <(compute_desired_spec | jq --raw-output '.peers[].harness')
	fi

	local desired initial_obs initial_plan op_results="[]" failed="false" timeout_hit="false"
	desired="$(compute_desired_spec)"
	initial_obs="$(observe_state "${desired}")"
	initial_plan="$(build_plan_json "${desired}" "${initial_obs}")"

	local op_ids=()
	while IFS= read -r op_id; do
		op_ids+=("${op_id}")
	done < <(jq --raw-output '.operations[].id' <<<"${initial_plan}")

	local op_id fresh_obs fresh_plan op_entry op_status dep dep_failed rc
	for op_id in "${op_ids[@]}"; do
		fresh_obs="$(observe_state "${desired}")"
		fresh_plan="$(build_plan_json "${desired}" "${fresh_obs}")"
		op_entry="$(jq --arg id "${op_id}" '.operations[] | select(.id == $id)' <<<"${fresh_plan}")"
		op_status="$(jq --raw-output '.status' <<<"${op_entry}")"

		if [[ "${op_status}" == "satisfied" ]]; then
			log_info "[skip] ${op_id}: postcondition already satisfied"
			op_results="$(jq --arg id "${op_id}" '. + [{id: $id, outcome: "skipped"}]' <<<"${op_results}")"
			continue
		fi

		dep_failed="false"
		while IFS= read -r dep; do
			if jq --exit-status --arg dep "${dep}" '.[] | select(.id == $dep and (.outcome == "failed" or .outcome == "timed_out" or .outcome == "skipped_dependency_failed"))' <<<"${op_results}" >/dev/null 2>&1; then
				dep_failed="true"
				break
			fi
		done < <(jq --raw-output '.depends_on[]?' <<<"${op_entry}")

		if [[ "${dep_failed}" == "true" ]]; then
			log_info "[skip] ${op_id}: upstream dependency failed"
			op_results="$(jq --arg id "${op_id}" '. + [{id: $id, outcome: "skipped_dependency_failed"}]' <<<"${op_results}")"
			continue
		fi

		log_info "[apply] ${op_id}"
		rc=0
		case "${op_id}" in
		ensure-workspace)
			op_ensure_workspace "${desired}" || rc=$?
			;;
		ensure-mux-session)
			op_ensure_mux_session || rc=$?
			;;
		ensure-pane-broker)
			op_ensure_pane_broker "${desired}" || rc=$?
			;;
		ensure-broker-ready)
			op_ensure_broker_ready || rc=$?
			;;
		ensure-config-*)
			local role="${op_id#ensure-config-}"
			local peer_json
			peer_json="$(jq --arg role "${role}" '.peers[] | select(.role == $role)' <<<"${desired}")"
			op_ensure_config_peer "${peer_json}" || rc=$?
			;;
		ensure-pane-*)
			local role="${op_id#ensure-pane-}"
			local peer_json
			peer_json="$(jq --arg role "${role}" '.peers[] | select(.role == $role)' <<<"${desired}")"
			op_ensure_pane_peer "${peer_json}" || rc=$?
			;;
		*)
			log_err "unknown plan operation: ${op_id}"
			rc="${EXIT_FAIL}"
			;;
		esac

		if [[ ${rc} -ne 0 ]]; then
			if [[ ${rc} -eq "${EXIT_TIMEOUT}" ]]; then
				timeout_hit="true"
				op_results="$(jq --arg id "${op_id}" '. + [{id: $id, outcome: "timed_out"}]' <<<"${op_results}")"
			else
				failed="true"
				op_results="$(jq --arg id "${op_id}" '. + [{id: $id, outcome: "failed"}]' <<<"${op_results}")"
			fi
			continue
		fi

		# Re-observe after operation and verify postcondition.
		fresh_obs="$(observe_state "${desired}")"
		fresh_plan="$(build_plan_json "${desired}" "${fresh_obs}")"
		op_status="$(jq --raw-output --arg id "${op_id}" '.operations[] | select(.id == $id) | .status' <<<"${fresh_plan}")"
		if [[ "${op_status}" != "satisfied" ]]; then
			log_err "postcondition verification failed after ${op_id}"
			failed="true"
			op_results="$(jq --arg id "${op_id}" '. + [{id: $id, outcome: "failed"}]' <<<"${op_results}")"
		else
			op_results="$(jq --arg id "${op_id}" '. + [{id: $id, outcome: "applied"}]' <<<"${op_results}")"
		fi
	done

	local final_obs final_plan
	final_obs="$(observe_state "${desired}")"
	final_plan="$(build_plan_json "${desired}" "${final_obs}")"

	local apply_json
	apply_json="$(jq --null-input --sort-keys \
		--arg run_id "${OPT_RUN_ID}" \
		--arg backend "${OPT_BACKEND}" \
		--arg scenario "${OPT_SCENARIO}" \
		--argjson results "${op_results}" \
		--argjson final_plan "${final_plan}" \
		'{
      run_id: $run_id,
      backend: $backend,
      scenario: $scenario,
      converged: $final_plan.summary.converged,
      operations: $results,
      summary: $final_plan.summary
    }')"

	if [[ "${OPT_JSON}" == "true" ]]; then
		printf '%s\n' "${apply_json}"
	else
		printf 'Apply completed: run-id=%s converged=%s\n' "${OPT_RUN_ID}" "$(jq --raw-output '.converged' <<<"${apply_json}")"
	fi

	if [[ "${timeout_hit}" == "true" ]]; then
		return "${EXIT_TIMEOUT}"
	fi
	if [[ "${failed}" == "true" ]] || [[ "$(jq --raw-output '.converged' <<<"${apply_json}")" != "true" ]]; then
		return "${EXIT_FAIL}"
	fi
	return 0
}

wait_screen_contains() {
	local role="$1"
	local needle="$2"
	local deadline="$3"
	local screen
	while true; do
		screen="$(mux_capture_screen "${role}" 2>/dev/null || true)"
		if grep --quiet --fixed-strings "${needle}" <<<"${screen}"; then
			return 0
		fi
		if deadline_expired "${deadline}"; then
			log_err "timed out waiting for '${needle}' in pane ${role}"
			printf '--- captured screen (%s) ---\n%s\n' "${role}" "${screen}" >&2
			return "${EXIT_TIMEOUT}"
		fi
		sleep 0.2
	done
}

dump_failure_diagnostics() {
	local desired_json="$1"
	local role screen
	for role in broker $(jq --raw-output '.peers[].role' <<<"${desired_json}"); do
		screen="$(mux_capture_screen "${role}" 2>/dev/null || true)"
		if [[ -n "${screen}" ]]; then
			printf '=== diagnostic pane capture (%s) ===\n%s\n' "${role}" "${screen}" >&2
		fi
	done
}

wait_live_tools_ack() {
	local role="$1"
	local deadline="$2"
	local desired_json="$3"
	local screen verify_json err_msg saw_ack_deadline=""
	while true; do
		screen="$(mux_capture_screen "${role}" 2>/dev/null || true)"
		verify_json="$(python3 "${LIB_DIR}/live_verify.py" --check-tools <<<"${screen}" 2>/dev/null || true)"
		if [[ -n "${verify_json}" ]] && jq --exit-status '.ok == true' <<<"${verify_json}" >/dev/null 2>&1; then
			return 0
		fi
		err_msg="$(jq --raw-output '.error // ""' <<<"${verify_json}" 2>/dev/null || true)"
		if [[ -n "${err_msg}" && "${err_msg}" != missing\ ACK_TOOLS=* ]]; then
			if [[ -z "${saw_ack_deadline}" ]]; then
				saw_ack_deadline="$(($(date +%s) + 8))"
			elif [[ "$(date +%s)" -ge "${saw_ack_deadline}" ]]; then
				log_err "live peer ${role}: ${err_msg}"
				dump_failure_diagnostics "${desired_json}"
				return "${EXIT_FAIL}"
			fi
		fi
		if deadline_expired "${deadline}"; then
			if [[ -n "${err_msg}" && "${err_msg}" != missing\ ACK_TOOLS=* ]]; then
				log_err "live peer ${role}: ${err_msg}"
				dump_failure_diagnostics "${desired_json}"
				return "${EXIT_FAIL}"
			fi
			log_err "timed out waiting for live tool audit output in pane ${role}"
			dump_failure_diagnostics "${desired_json}"
			return "${EXIT_TIMEOUT}"
		fi
		sleep 0.25
	done
}

cmd_verify() {
	local desired obs port mcp_url db_path nonce
	desired="$(compute_desired_spec)"
	obs="$(observe_state "${desired}")"
	port="$(read_broker_port)"
	db_path="${RUN_DIR}/broker.sqlite3"
	nonce="e2e-nonce-${OPT_RUN_ID}-$(date +%s)-$$"

	if [[ -z "${port}" ]] || [[ "$(jq --raw-output '.broker.healthz_ok' <<<"${obs}")" != "true" ]]; then
		log_err "broker is not healthy for run ${OPT_RUN_ID}"
		return "${EXIT_FAIL}"
	fi
	mcp_url="http://127.0.0.1:${port}/mcp"

	# 1. Verify MCP endpoint and all 5 tool schemas directly.
	local probe_json
	if ! probe_json="$(python3 "${LIB_DIR}/mcp_client.py" --probe-mcp --url "${mcp_url}" --timeout-seconds 15)"; then
		log_err "MCP endpoint verification failed: ${probe_json}"
		return "${EXIT_FAIL}"
	fi

	# 2. Verify panes alive and sessions registered in HTTP /sessions and SQLite.
	local peer_roles=() peer_sids=()
	while IFS= read -r row; do
		peer_roles+=("$(jq --raw-output '.role' <<<"${row}")")
		peer_sids+=("$(jq --raw-output '.session_id' <<<"${row}")")
	done < <(jq --compact-output '.peers[]' <<<"${desired}")

	local alpha_role="${peer_roles[0]}"
	local beta_role="${peer_roles[1]}"
	local alpha_sid="${peer_sids[0]}"
	local beta_sid="${peer_sids[1]}"

	local i
	for ((i = 0; i < ${#peer_roles[@]}; i++)); do
		local r="${peer_roles[$i]}"
		local sid="${peer_sids[$i]}"
		if ! jq --exit-status --arg r "${r}" '.peers[] | select(.role == $r and .pane_alive == true)' <<<"${obs}" >/dev/null 2>&1; then
			log_err "pane for role ${r} is not alive"
			dump_failure_diagnostics "${desired}"
			return "${EXIT_FAIL}"
		fi
		if ! jq --exit-status --arg sid "${sid}" '.broker.sessions[] | select(.session_id == $sid)' <<<"${obs}" >/dev/null 2>&1; then
			log_err "session ${sid} missing from GET /sessions"
			dump_failure_diagnostics "${desired}"
			return "${EXIT_FAIL}"
		fi
		if ! jq --exit-status --arg sid "${sid}" '.sqlite.sessions[] | select(.session_id == $sid)' <<<"${obs}" >/dev/null 2>&1; then
			log_err "session ${sid} missing from SQLite sessions table"
			dump_failure_diagnostics "${desired}"
			return "${EXIT_FAIL}"
		fi
	done

	local deadline
	deadline="$(deadline_from_now "${OPT_TIMEOUT_SECONDS}")"

	if [[ "${OPT_SCENARIO}" == "mock" ]]; then
		# 3. Verify captured PTY tool list and banner on every mock peer.
		local r screen tool
		for ((i = 0; i < ${#peer_roles[@]}; i++)); do
			r="${peer_roles[$i]}"
			screen="$(mux_capture_screen "${r}")"
			if ! grep --quiet --fixed-strings "[BANNER] agentelegraph-e2e=${OPT_RUN_ID} role=${r}" <<<"${screen}"; then
				log_err "missing descriptive banner in pane ${r}"
				dump_failure_diagnostics "${desired}"
				return "${EXIT_FAIL}"
			fi
			for tool in register list_sessions send_message revoke_message wait_for_message; do
				if ! grep --quiet --fixed-strings "${tool}" <<<"${screen}"; then
					log_err "missing MCP tool '${tool}' in captured pane ${r}"
					dump_failure_diagnostics "${desired}"
					return "${EXIT_FAIL}"
				fi
			done
		done

		# 4. Interactive PTY round-trip: alpha -> beta PING, beta -> alpha PONG, plus revoke_message check.
		mux_send_line "${beta_role}" "wait ${OPT_TIMEOUT_SECONDS} ${nonce}" || return $?
		wait_screen_contains "${beta_role}" "[WAIT_BEGIN] session_id=${beta_sid} timeout=${OPT_TIMEOUT_SECONDS} tag=${nonce}" "${deadline}" || return $?

		mux_send_line "${alpha_role}" "list" || return $?
		wait_screen_contains "${alpha_role}" "[SESSIONS]" "${deadline}" || return $?
		mux_send_line "${alpha_role}" "send ${beta_sid} PING ${nonce}" || return $?
		wait_screen_contains "${beta_role}" "[RECV]" "${deadline}" || return $?
		wait_screen_contains "${beta_role}" "PING ${nonce}" "${deadline}" || return $?

		mux_send_line "${alpha_role}" "wait ${OPT_TIMEOUT_SECONDS} ${nonce}" || return $?
		wait_screen_contains "${alpha_role}" "[WAIT_BEGIN] session_id=${alpha_sid} timeout=${OPT_TIMEOUT_SECONDS} tag=${nonce}" "${deadline}" || return $?
		mux_send_line "${beta_role}" "send ${alpha_sid} PONG ${nonce}" || return $?
		wait_screen_contains "${alpha_role}" "[RECV]" "${deadline}" || return $?
		wait_screen_contains "${alpha_role}" "PONG ${nonce}" "${deadline}" || return $?

		mux_send_line "${alpha_role}" "send ${beta_sid} REVOKE_PROBE ${nonce}" || return $?
		wait_screen_contains "${alpha_role}" "to=${beta_sid} state=pending status=idle" "${deadline}" || return $?
		mux_send_line "${alpha_role}" "revoke last" || return $?
		wait_screen_contains "${alpha_role}" "[REVOKED]" "${deadline}" || return $?

		# 5. Verify SQLite rows for delivered PING, delivered PONG, and revoked REVOKE_PROBE.
		local ping_rows pong_rows revoked_rows
		ping_rows="$(sqlite3 -readonly -noinit "${db_path}" \
			"SELECT COUNT(*) FROM messages WHERE from_session = '${alpha_sid}' AND to_session = '${beta_sid}' AND delivery_state = 'delivered' AND body LIKE '%PING ${nonce}%';")" || return "${EXIT_FAIL}"
		pong_rows="$(sqlite3 -readonly -noinit "${db_path}" \
			"SELECT COUNT(*) FROM messages WHERE from_session = '${beta_sid}' AND to_session = '${alpha_sid}' AND delivery_state = 'delivered' AND body LIKE '%PONG ${nonce}%';")" || return "${EXIT_FAIL}"
		revoked_rows="$(sqlite3 -readonly -noinit "${db_path}" \
			"SELECT COUNT(*) FROM messages WHERE from_session = '${alpha_sid}' AND to_session = '${beta_sid}' AND delivery_state = 'revoked' AND body LIKE '%REVOKE_PROBE ${nonce}%';")" || return "${EXIT_FAIL}"

		if [[ "${ping_rows}" -lt 1 || "${pong_rows}" -lt 1 || "${revoked_rows}" -lt 1 ]]; then
			log_err "SQLite verification failed: ping=${ping_rows} pong=${pong_rows} revoked=${revoked_rows}"
			dump_failure_diagnostics "${desired}"
			return "${EXIT_FAIL}"
		fi
	else
		# Live interactive AI CLI verification: audit all 5 tools in each peer and run nonce round-trip.
		# Prompts avoid typing literal sentinel markers or checked tool names so PTY echo cannot pass verification.
		local r
		for ((i = 0; i < ${#peer_roles[@]}; i++)); do
			r="${peer_roles[$i]}"
			mux_send_line "${r}" "Inspect every active MCP tool exposed by this session's agentelegraph or broker server and print one plain line beginning with the 9-letter prefix ACK_TOOLS immediately followed by an equals sign and all callable MCP tool names separated by commas." || return $?
			wait_live_tools_ack "${r}" "${deadline}" "${desired}" || return $?
		done

		mux_send_line "${beta_role}" "Listen for an inbound message from ${alpha_sid} carrying token ${nonce} (via your wait tool or channel notification), then reply to ${alpha_sid} with the two-part payload built by joining the uppercase word PONG, one space, and ${nonce}." || return $?
		mux_send_line "${alpha_role}" "Send a message to ${beta_sid} whose body joins the uppercase word PING, one space, and ${nonce}. Then await the reply from ${beta_sid} carrying PONG and ${nonce}, and once received print one plain line joining ROUND_TRIP with _DONE=${nonce}." || return $?

		while true; do
			local ping_rows pong_rows alpha_screen sentinel_json
			ping_rows="$(sqlite3 -readonly -noinit "${db_path}" \
				"SELECT COUNT(*) FROM messages WHERE from_session = '${alpha_sid}' AND to_session = '${beta_sid}' AND delivery_state = 'delivered' AND body LIKE '%PING ${nonce}%';" 2>/dev/null || printf '0')"
			pong_rows="$(sqlite3 -readonly -noinit "${db_path}" \
				"SELECT COUNT(*) FROM messages WHERE from_session = '${beta_sid}' AND to_session = '${alpha_sid}' AND delivery_state = 'delivered' AND body LIKE '%PONG ${nonce}%';" 2>/dev/null || printf '0')"
			if [[ "${ping_rows}" -ge 1 && "${pong_rows}" -ge 1 ]]; then
				alpha_screen="$(mux_capture_screen "${alpha_role}" 2>/dev/null || true)"
				sentinel_json="$(python3 "${LIB_DIR}/live_verify.py" --check-sentinel "ROUND_TRIP_DONE=${nonce}" <<<"${alpha_screen}" 2>/dev/null || true)"
				if [[ -n "${sentinel_json}" ]] && jq --exit-status '.ok == true' <<<"${sentinel_json}" >/dev/null 2>&1; then
					break
				fi
			fi
			if deadline_expired "${deadline}"; then
				log_err "timed out waiting for live round-trip nonce ${nonce}"
				dump_failure_diagnostics "${desired}"
				return "${EXIT_TIMEOUT}"
			fi
			sleep 1
		done
	fi

	local final_obs verify_json
	final_obs="$(observe_state "${desired}")"
	verify_json="$(jq --null-input --sort-keys \
		--arg run_id "${OPT_RUN_ID}" \
		--arg backend "${OPT_BACKEND}" \
		--arg scenario "${OPT_SCENARIO}" \
		--arg nonce "${nonce}" \
		--argjson probe "${probe_json}" \
		--argjson sqlite "${final_obs}" \
		'{
      ok: true,
      run_id: $run_id,
      backend: $backend,
      scenario: $scenario,
      nonce: $nonce,
      mcp_tools: $probe.tools,
      sessions_count: ($sqlite.sqlite.sessions | length),
      message_counts: $sqlite.sqlite.message_counts
    }')"

	if [[ "${OPT_JSON}" == "true" ]]; then
		printf '%s\n' "${verify_json}"
	else
		printf 'PASS: verified agentelegraph-e2e (run-id: %s, backend: %s, scenario: %s, nonce: %s)\n' \
			"${OPT_RUN_ID}" "${OPT_BACKEND}" "${OPT_SCENARIO}" "${nonce}"
		printf '  mcp_tools:      %s\n' "$(jq --raw-output '.mcp_tools | join(", ")' <<<"${verify_json}")"
		printf '  sessions:       %s\n' "$(jq --raw-output '.sessions_count' <<<"${verify_json}")"
		printf '  message_counts: delivered=%s revoked=%s pending=%s\n' \
			"$(jq --raw-output '.message_counts.delivered' <<<"${verify_json}")" \
			"$(jq --raw-output '.message_counts.revoked' <<<"${verify_json}")" \
			"$(jq --raw-output '.message_counts.pending' <<<"${verify_json}")"
	fi
}

terminate_recorded_pid() {
	local pid_file="$1"
	local pid="" raw_pid="" cmdline deadline ps_bin=""
	if [[ ! -f "${pid_file}" || ! -r "${pid_file}" ]]; then
		return 0
	fi
	raw_pid="$(<"${pid_file}")"
	pid="${raw_pid//[[:space:]]/}"
	if [[ ! "${pid}" =~ ^[0-9]+$ ]]; then
		return 0
	fi
	ps_bin="$(resolve_ps_bin)"
	if [[ -n "${ps_bin}" ]]; then
		cmdline="$("${ps_bin}" -o command= -p "${pid}" 2>/dev/null || true)"
		if [[ -z "${cmdline}" ]]; then
			return 0
		fi
		if [[ "${cmdline}" != *"agentelegraph-e2e-${OPT_RUN_ID}"* ]]; then
			log_info "[teardown] skipping PID ${pid}: command does not belong to ${OPT_RUN_ID}"
			return 0
		fi
	fi

	kill -TERM "${pid}" 2>/dev/null || true
	deadline="$(deadline_from_now 3)"
	while kill -0 "${pid}" 2>/dev/null; do
		if deadline_expired "${deadline}"; then
			if [[ -n "${ps_bin}" ]]; then
				cmdline="$("${ps_bin}" -o command= -p "${pid}" 2>/dev/null || true)"
				if [[ "${cmdline}" == *"agentelegraph-e2e-${OPT_RUN_ID}"* ]]; then
					kill -KILL "${pid}" 2>/dev/null || true
				fi
			else
				kill -KILL "${pid}" 2>/dev/null || true
			fi
			break
		fi
		sleep 0.1
	done
}

cmd_teardown() {
	local port pids_cancelled="false" mux_torn_down="false" dir_removed="false"
	port="$(read_broker_port)"

	if [[ "${OPT_DRY_RUN}" == "true" ]]; then
		local dry_json
		dry_json="$(jq --null-input --sort-keys \
			--arg run_id "${OPT_RUN_ID}" \
			--arg backend "${OPT_BACKEND}" \
			--arg run_dir "${RUN_DIR}" \
			--arg port "${port}" \
			--argjson keep_temp "${OPT_KEEP_TEMP}" \
			'{
        dry_run: true,
        run_id: $run_id,
        backend: $backend,
        would_cancel_waiters_port: (if $port == "" then null else ($port | tonumber) end),
        would_stop_pids_in: ($run_dir + "/pids"),
        would_teardown_mux: true,
        would_remove_run_dir: ($keep_temp | not)
      }')"
		if [[ "${OPT_JSON}" == "true" ]]; then
			printf '%s\n' "${dry_json}"
		else
			printf 'Teardown dry-run: run_id=%s backend=%s run_dir=%s keep_temp=%s\n' \
				"${OPT_RUN_ID}" "${OPT_BACKEND}" "${RUN_DIR}" "${OPT_KEEP_TEMP}"
		fi
		return 0
	fi

	if [[ -n "${port}" ]]; then
		if curl --noproxy '*' --silent --show-error --fail --max-time 2 \
			--request POST "http://127.0.0.1:${port}/waiters/cancel" \
			--header "Content-Type: application/json" \
			--data '{"all":true}' >/dev/null 2>&1; then
			pids_cancelled="true"
		fi
	fi

	if [[ -d "${RUN_DIR}/pids" ]]; then
		local pid_file
		shopt -s nullglob
		for pid_file in "${RUN_DIR}/pids"/*.pid; do
			terminate_recorded_pid "${pid_file}"
		done
		shopt -u nullglob
	fi

	mux_teardown_run
	mux_torn_down="true"

	if [[ "${OPT_KEEP_TEMP}" != "true" && -d "${RUN_DIR}" ]]; then
		if [[ "${RUN_DIR}" == */agentelegraph-e2e-"${OPT_RUN_ID}" ]]; then
			rm --recursive --force -- "${RUN_DIR}"
			dir_removed="true"
		else
			log_err "refusing to delete unexpected run_dir path: ${RUN_DIR}"
			return "${EXIT_FAIL}"
		fi
	fi

	local td_json
	td_json="$(jq --null-input --sort-keys \
		--arg run_id "${OPT_RUN_ID}" \
		--arg backend "${OPT_BACKEND}" \
		--arg run_dir "${RUN_DIR}" \
		--argjson waiters_cancelled "${pids_cancelled}" \
		--argjson mux_torn_down "${mux_torn_down}" \
		--argjson run_dir_removed "${dir_removed}" \
		--argjson keep_temp "${OPT_KEEP_TEMP}" \
		'{
      ok: true,
      run_id: $run_id,
      backend: $backend,
      run_dir: $run_dir,
      waiters_cancelled: $waiters_cancelled,
      mux_torn_down: $mux_torn_down,
      run_dir_removed: $run_dir_removed,
      keep_temp: $keep_temp
    }')"

	if [[ "${OPT_JSON}" == "true" ]]; then
		printf '%s\n' "${td_json}"
	else
		printf 'Teardown complete: run-id=%s backend=%s removed_run_dir=%s\n' \
			"${OPT_RUN_ID}" "${OPT_BACKEND}" "${dir_removed}"
	fi
}

cmd_run() {
	if [[ "${OPT_DRY_RUN}" == "true" ]]; then
		cmd_plan
		return 0
	fi

	local json_orig="${OPT_JSON}"
	local rc=0 plan_out="" apply_out="" verify_out="" td_out=""

	# Ensure teardown executes on EXIT, INT, or TERM even if apply/verify fails.
	_run_cleanup_trap() {
		trap - EXIT INT TERM
		OPT_JSON="true"
		cmd_teardown >/dev/null 2>&1 || true
	}
	trap _run_cleanup_trap EXIT INT TERM

	if [[ "${json_orig}" == "true" ]]; then
		OPT_JSON="true"
		plan_out="$(cmd_plan)" || rc=$?
		if [[ ${rc} -eq 0 ]]; then
			apply_out="$(cmd_apply)" || rc=$?
		fi
		if [[ ${rc} -eq 0 ]]; then
			verify_out="$(cmd_verify)" || rc=$?
		fi
		trap - EXIT INT TERM
		td_out="$(cmd_teardown)" || true

		jq --exit-status . <<<"${plan_out}" >/dev/null 2>&1 || plan_out="null"
		jq --exit-status . <<<"${apply_out}" >/dev/null 2>&1 || apply_out="null"
		jq --exit-status . <<<"${verify_out}" >/dev/null 2>&1 || verify_out="null"
		jq --exit-status . <<<"${td_out}" >/dev/null 2>&1 || td_out="null"

		jq --null-input --sort-keys \
			--arg run_id "${OPT_RUN_ID}" \
			--arg backend "${OPT_BACKEND}" \
			--arg scenario "${OPT_SCENARIO}" \
			--argjson exit_code "${rc}" \
			--argjson plan "${plan_out}" \
			--argjson apply "${apply_out}" \
			--argjson verify "${verify_out}" \
			--argjson teardown "${td_out}" \
			'{
        ok: ($exit_code == 0),
        exit_code: $exit_code,
        run_id: $run_id,
        backend: $backend,
        scenario: $scenario,
        plan: $plan,
        apply: $apply,
        verify: $verify,
        teardown: $teardown
      }'
		return "${rc}"
	fi

	cmd_plan || rc=$?
	if [[ ${rc} -eq 0 ]]; then
		cmd_apply || rc=$?
	fi
	if [[ ${rc} -eq 0 ]]; then
		cmd_verify || rc=$?
	fi
	trap - EXIT INT TERM
	cmd_teardown || true
	return "${rc}"
}
