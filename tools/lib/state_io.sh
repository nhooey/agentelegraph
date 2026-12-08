#!/usr/bin/env bash
# State observation, desired-spec construction, plan building, and human renderers for agentelegraph-mux-e2e.

# shellcheck disable=SC2034
EXIT_OK=0
EXIT_FAIL=1
EXIT_USAGE=2
# shellcheck disable=SC2034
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
	realpath --canonicalize-missing "$1" 2>/dev/null || realpath "$1"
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

parse_checkpoints_json() {
	local raw_checkpoints="${1:-}"
	if [[ -z "${raw_checkpoints}" ]]; then
		printf '[]'
		return 0
	fi
	if [[ "${raw_checkpoints}" == ,* || "${raw_checkpoints}" == *, || "${raw_checkpoints}" == *,,* ]]; then
		log_err "--checkpoints contains an empty entry: ${raw_checkpoints}"
		return "${EXIT_USAGE}"
	fi

	local items=()
	IFS=',' read -r -a items <<<"${raw_checkpoints}"
	if [[ "${#items[@]}" -eq 0 ]]; then
		log_err "--checkpoints must specify at least one duration"
		return "${EXIT_USAGE}"
	fi

	local checkpoints_json="[]"
	local prev_secs=0
	local item num unit secs
	for item in "${items[@]}"; do
		item="${item#"${item%%[![:space:]]*}"}"
		item="${item%"${item##*[![:space:]]}"}"
		if [[ ! "${item}" =~ ^[1-9][0-9]*[smh]$ ]]; then
			log_err "invalid --checkpoints duration '${item}' (expected positive integer with s, m, or h suffix, e.g. 10s,1m,5m)"
			return "${EXIT_USAGE}"
		fi
		unit="${item: -1}"
		num="${item%[smh]}"
		case "${unit}" in
		s) secs=$((num)) ;;
		m) secs=$((num * 60)) ;;
		h) secs=$((num * 3600)) ;;
		*)
			log_err "invalid --checkpoints duration unit '${unit}' in '${item}'"
			return "${EXIT_USAGE}"
			;;
		esac
		if [[ "${secs}" -le "${prev_secs}" ]]; then
			log_err "--checkpoints durations must be strictly increasing (got '${item}' after ${prev_secs}s)"
			return "${EXIT_USAGE}"
		fi
		prev_secs="${secs}"
		checkpoints_json="$(jq \
			--arg label "${item}" \
			--argjson seconds "${secs}" \
			'. + [{label: $label, seconds: $seconds}]' <<<"${checkpoints_json}")"
	done

	printf '%s' "${checkpoints_json}"
}

compute_desired_spec() {
	local peers_json checkpoints_json
	peers_json="$(build_peers_spec_json "${OPT_AGENTS}")"
	checkpoints_json="$(parse_checkpoints_json "${OPT_CHECKPOINTS:-}")"

	jq --null-input --sort-keys \
		--arg run_id "${OPT_RUN_ID}" \
		--arg prefix "agentelegraph-e2e-${OPT_RUN_ID}" \
		--arg backend "${OPT_BACKEND}" \
		--arg scenario "${OPT_SCENARIO}" \
		--arg run_dir "${RUN_DIR}" \
		--argjson timeout_seconds "${OPT_TIMEOUT_SECONDS}" \
		--argjson checkpoints "${checkpoints_json}" \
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
	if [[ -n "${OPT_CHECKPOINTS:-}" ]]; then
		printf 'Checkpoints: 0s (initial), %s\n' "${OPT_CHECKPOINTS}"
	fi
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
