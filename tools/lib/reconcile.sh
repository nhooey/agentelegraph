#!/usr/bin/env bash
# Declarative reconciliation operations and `apply` command for agentelegraph-mux-e2e.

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
				"${ASSETS_DIR}/plugins/harnesses/antigravity/mcp_config.json" >"${pdir}/mcp_config.json"
			rewrite_hooks_json_with_broker \
				"${ASSETS_DIR}/plugins/harnesses/antigravity/hooks.json" \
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
			cp --force "${ASSETS_DIR}/plugins/harnesses/claude/.claude-plugin/plugin.json" "${cdir}/.claude-plugin/plugin.json"
			rewrite_hooks_json_with_broker \
				"${ASSETS_DIR}/plugins/harnesses/claude/hooks/hooks.json" \
				"${cdir}/hooks/hooks.json"
			cp --force "${skill_src}" "${cdir}/skills/agentelegraph/SKILL.md"
			;;
		codex)
			local xdir="${work_dir}/.codex/plugins/agentelegraph-e2e"
			mkdir --parents "${xdir}/.codex-plugin" "${xdir}/skills/agentelegraph"
			cp --force "${ASSETS_DIR}/plugins/harnesses/codex/.codex-plugin/plugin.json" "${xdir}/.codex-plugin/plugin.json"
			jq --arg url "${mcp_url}" '.mcpServers.agentelegraph.url = $url' \
				"${ASSETS_DIR}/plugins/harnesses/codex/.mcp.json" >"${xdir}/.mcp.json"
			cp --force "${skill_src}" "${xdir}/skills/agentelegraph/SKILL.md"
			;;
		opencode)
			local odir="${work_dir}/.opencode"
			mkdir --parents "${odir}/plugins" "${odir}/skills/agentelegraph"
			cp --force "${ASSETS_DIR}/plugins/harnesses/opencode/agentelegraph.ts" "${odir}/plugins/agentelegraph.ts"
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
