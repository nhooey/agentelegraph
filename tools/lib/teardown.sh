#!/usr/bin/env bash
# Teardown and `run` lifecycle orchestration for agentelegraph-mux-e2e.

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

	if [[ "${json_orig}" == "true" && -n "${OPT_CHECKPOINTS:-}" ]]; then
		OPT_JSON="true"
		cmd_plan >/dev/null || rc=$?
		if [[ ${rc} -eq 0 ]]; then
			cmd_apply >/dev/null || rc=$?
		fi
		if [[ ${rc} -eq 0 ]]; then
			cmd_verify || rc=$?
		else
			emit_soak_summary "fail" 0 0 0 "${rc}"
		fi
		trap - EXIT INT TERM
		cmd_teardown >/dev/null || true
		return "${rc}"
	fi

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
