#!/usr/bin/env bash
# End-to-end verification helpers and `verify` command for agentelegraph-mux-e2e.

LAST_VERIFY_PASS_JSON=""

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
	local port sessions_raw role screen log_file

	port="$(read_broker_port)"
	if [[ -n "${port}" ]]; then
		sessions_raw="$(curl --noproxy '*' --silent --show-error --fail --max-time 2 "http://127.0.0.1:${port}/sessions" 2>/dev/null || true)"
		if [[ -n "${sessions_raw}" ]]; then
			printf '=== diagnostic GET /sessions ===\n%s\n' "${sessions_raw}" >&2
		fi
	fi

	screen="$(mux_capture_screen "broker" 2>/dev/null || true)"
	if [[ -n "${screen}" ]]; then
		printf '=== diagnostic pane capture (broker) ===\n%s\n' "${screen}" >&2
	fi
	while IFS= read -r role; do
		screen="$(mux_capture_screen "${role}" 2>/dev/null || true)"
		if [[ -n "${screen}" ]]; then
			printf '=== diagnostic pane capture (%s) ===\n%s\n' "${role}" "${screen}" >&2
		fi
	done < <(jq --raw-output '.peers[].role' <<<"${desired_json}")

	if [[ -d "${RUN_DIR}/logs" ]]; then
		shopt -s nullglob
		for log_file in "${RUN_DIR}/logs"/*.log; do
			printf '=== diagnostic log tail (%s) ===\n' "${log_file}" >&2
			tail --lines=40 "${log_file}" >&2 || true
		done
		shopt -u nullglob
	fi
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

check_soak_liveness() {
	local desired_json="$1"
	local checkpoint_label="$2"
	local port broker_pid_json health_raw mux_json peer_row role pid_file peer_pid_json

	broker_pid_json="$(read_pid_state_json "${RUN_DIR}/pids/broker.pid")"
	if [[ "$(jq --raw-output '.alive' <<<"${broker_pid_json}")" != "true" ]]; then
		log_err "broker process exited early before checkpoint t+${checkpoint_label}"
		dump_failure_diagnostics "${desired_json}"
		return "${EXIT_FAIL}"
	fi

	port="$(read_broker_port)"
	if [[ -z "${port}" ]]; then
		log_err "broker port missing before checkpoint t+${checkpoint_label}"
		dump_failure_diagnostics "${desired_json}"
		return "${EXIT_FAIL}"
	fi
	health_raw="$(curl --noproxy '*' --silent --show-error --fail --max-time 2 "http://127.0.0.1:${port}/healthz" 2>/dev/null || true)"
	if [[ -z "${health_raw}" ]] || ! jq --exit-status '.status == "ok"' <<<"${health_raw}" >/dev/null 2>&1; then
		log_err "broker /healthz failed early before checkpoint t+${checkpoint_label}"
		dump_failure_diagnostics "${desired_json}"
		return "${EXIT_FAIL}"
	fi

	mux_json="$(mux_observe 2>/dev/null || true)"
	if [[ -z "${mux_json}" ]] || ! jq --exit-status '.panes[] | select(.role == "broker" and .alive == true)' <<<"${mux_json}" >/dev/null 2>&1; then
		log_err "broker pane died early before checkpoint t+${checkpoint_label}"
		dump_failure_diagnostics "${desired_json}"
		return "${EXIT_FAIL}"
	fi

	while IFS= read -r peer_row; do
		role="$(jq --raw-output '.role' <<<"${peer_row}")"
		pid_file="$(jq --raw-output '.pid_file' <<<"${peer_row}")"
		peer_pid_json="$(read_pid_state_json "${pid_file}")"
		if [[ "$(jq --raw-output '.alive' <<<"${peer_pid_json}")" != "true" ]]; then
			log_err "peer process ${role} exited early before checkpoint t+${checkpoint_label}"
			dump_failure_diagnostics "${desired_json}"
			return "${EXIT_FAIL}"
		fi
		if ! jq --exit-status --arg role "${role}" '.panes[] | select(.role == $role and .alive == true)' <<<"${mux_json}" >/dev/null 2>&1; then
			log_err "peer pane ${role} died early before checkpoint t+${checkpoint_label}"
			dump_failure_diagnostics "${desired_json}"
			return "${EXIT_FAIL}"
		fi
	done < <(jq --compact-output '.peers[]' <<<"${desired_json}")

	return 0
}

wait_until_checkpoint() {
	local desired_json="$1"
	local t0="$2"
	local target_seconds="$3"
	local checkpoint_label="$4"
	local target_epoch now remaining
	target_epoch=$((t0 + target_seconds))

	while true; do
		now="$(date +%s)"
		if [[ "${now}" -ge "${target_epoch}" ]]; then
			return 0
		fi
		check_soak_liveness "${desired_json}" "${checkpoint_label}" || return $?
		remaining=$((target_epoch - now))
		if [[ "${remaining}" -gt 2 ]]; then
			sleep 2
		else
			sleep 1
		fi
	done
}

verify_checkpoint_pass() {
	local desired="$1"
	local checkpoint_label="$2"
	local checkpoint_index="$3"
	local total_checkpoints="$4"
	local elapsed_seconds="$5"

	LAST_VERIFY_PASS_JSON=""

	local obs port mcp_url db_path nonce
	obs="$(observe_state "${desired}")"
	port="$(read_broker_port)"
	db_path="${RUN_DIR}/broker.sqlite3"
	nonce="e2e-nonce-${OPT_RUN_ID}-cp${checkpoint_index}-$(date +%s)-$$"

	if [[ -z "${port}" ]] || [[ "$(jq --raw-output '.broker.healthz_ok' <<<"${obs}")" != "true" ]]; then
		log_err "broker is not healthy for run ${OPT_RUN_ID} at checkpoint t+${checkpoint_label}"
		dump_failure_diagnostics "${desired}"
		return "${EXIT_FAIL}"
	fi
	mcp_url="http://127.0.0.1:${port}/mcp"

	# 1. Verify MCP endpoint and all 5 tool schemas directly.
	local probe_json
	if ! probe_json="$(python3 "${LIB_DIR}/mcp_client.py" --probe-mcp --url "${mcp_url}" --timeout-seconds 15)"; then
		log_err "MCP endpoint verification failed at checkpoint t+${checkpoint_label}: ${probe_json}"
		dump_failure_diagnostics "${desired}"
		return "${EXIT_FAIL}"
	fi

	# 2. Verify panes alive and sessions registered in HTTP /sessions and SQLite.
	local peer_roles=() peer_sids=() row
	while IFS= read -r row; do
		peer_roles+=("$(jq --raw-output '.role' <<<"${row}")")
		peer_sids+=("$(jq --raw-output '.session_id' <<<"${row}")")
	done < <(jq --compact-output '.peers[]' <<<"${desired}")

	local peer_count="${#peer_roles[@]}"
	local pair_count="${peer_count}"
	if [[ "${peer_count}" -eq 2 ]]; then
		pair_count=1
	fi

	local i
	for ((i = 0; i < peer_count; i++)); do
		local r="${peer_roles[$i]}"
		local sid="${peer_sids[$i]}"
		if ! jq --exit-status --arg r "${r}" '.peers[] | select(.role == $r and .pane_alive == true)' <<<"${obs}" >/dev/null 2>&1; then
			log_err "pane for role ${r} is not alive at checkpoint t+${checkpoint_label}"
			dump_failure_diagnostics "${desired}"
			return "${EXIT_FAIL}"
		fi
		if ! jq --exit-status --arg sid "${sid}" '.broker.sessions[] | select(.session_id == $sid)' <<<"${obs}" >/dev/null 2>&1; then
			log_err "session ${sid} missing from GET /sessions at checkpoint t+${checkpoint_label}"
			dump_failure_diagnostics "${desired}"
			return "${EXIT_FAIL}"
		fi
		if ! jq --exit-status --arg sid "${sid}" '.sqlite.sessions[] | select(.session_id == $sid)' <<<"${obs}" >/dev/null 2>&1; then
			log_err "session ${sid} missing from SQLite sessions table at checkpoint t+${checkpoint_label}"
			dump_failure_diagnostics "${desired}"
			return "${EXIT_FAIL}"
		fi
	done

	local deadline
	deadline="$(deadline_from_now "${OPT_TIMEOUT_SECONDS}")"

	if [[ "${OPT_SCENARIO}" == "mock" ]]; then
		# 3. Verify captured PTY tool list and banner on every mock peer.
		local r screen tool
		for ((i = 0; i < peer_count; i++)); do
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

		# 4. Interactive PTY ring round-trip across all configured peers.
		local next_idx sender_role receiver_role sender_sid receiver_sid hop_nonce ping_rows pong_rows
		for ((i = 0; i < pair_count; i++)); do
			next_idx=$(((i + 1) % peer_count))
			sender_role="${peer_roles[$i]}"
			receiver_role="${peer_roles[$next_idx]}"
			sender_sid="${peer_sids[$i]}"
			receiver_sid="${peer_sids[$next_idx]}"
			hop_nonce="${nonce}-h${i}"

			mux_send_line "${receiver_role}" "wait ${OPT_TIMEOUT_SECONDS} ${hop_nonce}" || return $?
			wait_screen_contains "${receiver_role}" "[WAIT_BEGIN] session_id=${receiver_sid} timeout=${OPT_TIMEOUT_SECONDS} tag=${hop_nonce}" "${deadline}" || return $?

			mux_send_line "${sender_role}" "list" || return $?
			wait_screen_contains "${sender_role}" "[SESSIONS]" "${deadline}" || return $?
			mux_send_line "${sender_role}" "send ${receiver_sid} PING ${hop_nonce}" || return $?
			wait_screen_contains "${receiver_role}" "[RECV]" "${deadline}" || return $?
			wait_screen_contains "${receiver_role}" "PING ${hop_nonce}" "${deadline}" || return $?

			mux_send_line "${sender_role}" "wait ${OPT_TIMEOUT_SECONDS} ${hop_nonce}" || return $?
			wait_screen_contains "${sender_role}" "[WAIT_BEGIN] session_id=${sender_sid} timeout=${OPT_TIMEOUT_SECONDS} tag=${hop_nonce}" "${deadline}" || return $?
			mux_send_line "${receiver_role}" "send ${sender_sid} PONG ${hop_nonce}" || return $?
			wait_screen_contains "${sender_role}" "[RECV]" "${deadline}" || return $?
			wait_screen_contains "${sender_role}" "PONG ${hop_nonce}" "${deadline}" || return $?

			ping_rows="$(sqlite3 -readonly -noinit "${db_path}" \
				"SELECT COUNT(*) FROM messages WHERE from_session = '${sender_sid}' AND to_session = '${receiver_sid}' AND delivery_state = 'delivered' AND body LIKE '%PING ${hop_nonce}%';")" || return "${EXIT_FAIL}"
			pong_rows="$(sqlite3 -readonly -noinit "${db_path}" \
				"SELECT COUNT(*) FROM messages WHERE from_session = '${receiver_sid}' AND to_session = '${sender_sid}' AND delivery_state = 'delivered' AND body LIKE '%PONG ${hop_nonce}%';")" || return "${EXIT_FAIL}"
			if [[ "${ping_rows}" -lt 1 || "${pong_rows}" -lt 1 ]]; then
				log_err "SQLite verification failed for hop ${i} (${sender_role}<->${receiver_role}): ping=${ping_rows} pong=${pong_rows}"
				dump_failure_diagnostics "${desired}"
				return "${EXIT_FAIL}"
			fi
		done

		# 5. Verify revoke_message and its SQLite row.
		local alpha_role="${peer_roles[0]}"
		local alpha_sid="${peer_sids[0]}"
		local beta_sid="${peer_sids[1]}"
		mux_send_line "${alpha_role}" "send ${beta_sid} REVOKE_PROBE ${nonce}" || return $?
		wait_screen_contains "${alpha_role}" "to=${beta_sid} state=pending status=idle" "${deadline}" || return $?
		mux_send_line "${alpha_role}" "revoke last" || return $?
		wait_screen_contains "${alpha_role}" "[REVOKED]" "${deadline}" || return $?

		local revoked_rows
		revoked_rows="$(sqlite3 -readonly -noinit "${db_path}" \
			"SELECT COUNT(*) FROM messages WHERE from_session = '${alpha_sid}' AND to_session = '${beta_sid}' AND delivery_state = 'revoked' AND body LIKE '%REVOKE_PROBE ${nonce}%';")" || return "${EXIT_FAIL}"
		if [[ "${revoked_rows}" -lt 1 ]]; then
			log_err "SQLite verification failed: revoked=${revoked_rows}"
			dump_failure_diagnostics "${desired}"
			return "${EXIT_FAIL}"
		fi
	else
		# Live interactive AI CLI verification: audit all 5 tools in each peer and run ring nonce round-trips.
		# Prompts avoid typing literal sentinel markers or checked tool names so PTY echo cannot pass verification.
		local r
		for ((i = 0; i < peer_count; i++)); do
			r="${peer_roles[$i]}"
			mux_send_line "${r}" "Inspect every active MCP tool exposed by this session's agentelegraph or broker server and print one plain line beginning with the 9-letter prefix ACK_TOOLS immediately followed by an equals sign and all callable MCP tool names separated by commas." || return $?
			wait_live_tools_ack "${r}" "${deadline}" "${desired}" || return $?
		done

		local next_idx sender_role receiver_role sender_sid receiver_sid hop_nonce
		for ((i = 0; i < pair_count; i++)); do
			next_idx=$(((i + 1) % peer_count))
			sender_role="${peer_roles[$i]}"
			receiver_role="${peer_roles[$next_idx]}"
			sender_sid="${peer_sids[$i]}"
			receiver_sid="${peer_sids[$next_idx]}"
			hop_nonce="${nonce}-h${i}"

			mux_send_line "${receiver_role}" "Listen for an inbound message from ${sender_sid} carrying token ${hop_nonce} (via your wait tool or channel notification), then reply to ${sender_sid} with the two-part payload built by joining the uppercase word PONG, one space, and ${hop_nonce}." || return $?
			mux_send_line "${sender_role}" "Send a message to ${receiver_sid} whose body joins the uppercase word PING, one space, and ${hop_nonce}. Then await the reply from ${receiver_sid} carrying PONG and ${hop_nonce}, and once received print one plain line joining ROUND_TRIP with _DONE=${hop_nonce}." || return $?

			while true; do
				local ping_rows pong_rows sender_screen sentinel_json
				ping_rows="$(sqlite3 -readonly -noinit "${db_path}" \
					"SELECT COUNT(*) FROM messages WHERE from_session = '${sender_sid}' AND to_session = '${receiver_sid}' AND delivery_state = 'delivered' AND body LIKE '%PING ${hop_nonce}%';" 2>/dev/null || printf '0')"
				pong_rows="$(sqlite3 -readonly -noinit "${db_path}" \
					"SELECT COUNT(*) FROM messages WHERE from_session = '${receiver_sid}' AND to_session = '${sender_sid}' AND delivery_state = 'delivered' AND body LIKE '%PONG ${hop_nonce}%';" 2>/dev/null || printf '0')"
				if [[ "${ping_rows}" -ge 1 && "${pong_rows}" -ge 1 ]]; then
					sender_screen="$(mux_capture_screen "${sender_role}" 2>/dev/null || true)"
					sentinel_json="$(python3 "${LIB_DIR}/live_verify.py" --check-sentinel "ROUND_TRIP_DONE=${hop_nonce}" <<<"${sender_screen}" 2>/dev/null || true)"
					if [[ -n "${sentinel_json}" ]] && jq --exit-status '.ok == true' <<<"${sentinel_json}" >/dev/null 2>&1; then
						break
					fi
				fi
				if deadline_expired "${deadline}"; then
					log_err "timed out waiting for live round-trip nonce ${hop_nonce} (${sender_role}<->${receiver_role})"
					dump_failure_diagnostics "${desired}"
					return "${EXIT_TIMEOUT}"
				fi
				sleep 1
			done
		done
	fi

	local final_obs
	final_obs="$(observe_state "${desired}")"
	LAST_VERIFY_PASS_JSON="$(jq --null-input --sort-keys \
		--arg run_id "${OPT_RUN_ID}" \
		--arg backend "${OPT_BACKEND}" \
		--arg scenario "${OPT_SCENARIO}" \
		--arg nonce "${nonce}" \
		--arg checkpoint "${checkpoint_label}" \
		--argjson index "${checkpoint_index}" \
		--argjson total "${total_checkpoints}" \
		--argjson elapsed_seconds "${elapsed_seconds}" \
		--argjson peers_verified "${peer_count}" \
		--argjson pairs_verified "${pair_count}" \
		--argjson probe "${probe_json}" \
		--argjson sqlite "${final_obs}" \
		'{
      ok: true,
      run_id: $run_id,
      backend: $backend,
      scenario: $scenario,
      nonce: $nonce,
      checkpoint: $checkpoint,
      index: $index,
      total: $total,
      elapsed_seconds: $elapsed_seconds,
      peers_verified: $peers_verified,
      pairs_verified: $pairs_verified,
      mcp_tools: $probe.tools,
      sessions_count: ($sqlite.sqlite.sessions | length),
      message_counts: $sqlite.sqlite.message_counts
    }')"
}

emit_checkpoint_event() {
	local status="$1"
	local checkpoint_label="$2"
	local checkpoint_index="$3"
	local total_checkpoints="$4"
	local elapsed_seconds="$5"
	local exit_code="$6"

	if [[ "${OPT_JSON}" == "true" ]]; then
		if [[ "${status}" == "pass" ]]; then
			jq --compact-output --sort-keys \
				'. + {event: "checkpoint", status: "pass"}' <<<"${LAST_VERIFY_PASS_JSON}"
		else
			jq --null-input --compact-output --sort-keys \
				--arg run_id "${OPT_RUN_ID}" \
				--arg backend "${OPT_BACKEND}" \
				--arg scenario "${OPT_SCENARIO}" \
				--arg checkpoint "${checkpoint_label}" \
				--argjson index "${checkpoint_index}" \
				--argjson total "${total_checkpoints}" \
				--argjson elapsed_seconds "${elapsed_seconds}" \
				--argjson exit_code "${exit_code}" \
				'{
          event: "checkpoint",
          status: "fail",
          ok: false,
          run_id: $run_id,
          backend: $backend,
          scenario: $scenario,
          checkpoint: $checkpoint,
          index: $index,
          total: $total,
          elapsed_seconds: $elapsed_seconds,
          exit_code: $exit_code
        }'
		fi
		return 0
	fi

	if [[ "${status}" == "pass" ]]; then
		local nonce peers_v pairs_v delivered revoked
		nonce="$(jq --raw-output '.nonce' <<<"${LAST_VERIFY_PASS_JSON}")"
		peers_v="$(jq --raw-output '.peers_verified' <<<"${LAST_VERIFY_PASS_JSON}")"
		pairs_v="$(jq --raw-output '.pairs_verified' <<<"${LAST_VERIFY_PASS_JSON}")"
		delivered="$(jq --raw-output '.message_counts.delivered' <<<"${LAST_VERIFY_PASS_JSON}")"
		revoked="$(jq --raw-output '.message_counts.revoked' <<<"${LAST_VERIFY_PASS_JSON}")"
		if [[ "${checkpoint_index}" -eq 0 ]]; then
			printf '[PASS t+%s] checkpoint %s/%s (initial): nonce=%s peers=%s pairs=%s delivered=%s revoked=%s\n' \
				"${checkpoint_label}" "${checkpoint_index}" "${total_checkpoints}" "${nonce}" "${peers_v}" "${pairs_v}" "${delivered}" "${revoked}"
		else
			printf '[PASS t+%s] checkpoint %s/%s (elapsed=%ss): nonce=%s peers=%s pairs=%s delivered=%s revoked=%s\n' \
				"${checkpoint_label}" "${checkpoint_index}" "${total_checkpoints}" "${elapsed_seconds}" "${nonce}" "${peers_v}" "${pairs_v}" "${delivered}" "${revoked}"
		fi
	else
		if [[ "${checkpoint_index}" -eq 0 ]]; then
			printf '[FAIL t+%s] checkpoint %s/%s (initial): exit_code=%s\n' \
				"${checkpoint_label}" "${checkpoint_index}" "${total_checkpoints}" "${exit_code}"
		else
			printf '[FAIL t+%s] checkpoint %s/%s (elapsed=%ss): exit_code=%s\n' \
				"${checkpoint_label}" "${checkpoint_index}" "${total_checkpoints}" "${elapsed_seconds}" "${exit_code}"
		fi
	fi
}

emit_soak_summary() {
	local status="$1"
	local passed_count="$2"
	local total_count="$3"
	local elapsed_seconds="$4"
	local exit_code="$5"

	if [[ "${OPT_JSON}" == "true" ]]; then
		jq --null-input --compact-output --sort-keys \
			--arg status "${status}" \
			--arg run_id "${OPT_RUN_ID}" \
			--arg backend "${OPT_BACKEND}" \
			--arg scenario "${OPT_SCENARIO}" \
			--argjson checkpoints_passed "${passed_count}" \
			--argjson checkpoints_total "${total_count}" \
			--argjson elapsed_seconds "${elapsed_seconds}" \
			--argjson exit_code "${exit_code}" \
			'{
        event: "summary",
        status: $status,
        ok: ($exit_code == 0),
        exit_code: $exit_code,
        run_id: $run_id,
        backend: $backend,
        scenario: $scenario,
        checkpoints_passed: $checkpoints_passed,
        checkpoints_total: $checkpoints_total,
        elapsed_seconds: $elapsed_seconds
      }'
		return 0
	fi

	if [[ "${status}" == "pass" ]]; then
		printf 'PASS: verified agentelegraph-e2e soak (run-id: %s, backend: %s, scenario: %s, checkpoints: %s/%s, elapsed: %ss)\n' \
			"${OPT_RUN_ID}" "${OPT_BACKEND}" "${OPT_SCENARIO}" "${passed_count}" "${total_count}" "${elapsed_seconds}"
	else
		printf 'FAIL: agentelegraph-e2e soak failed (run-id: %s, checkpoints_passed: %s/%s, elapsed: %ss, exit_code: %s)\n' \
			"${OPT_RUN_ID}" "${passed_count}" "${total_count}" "${elapsed_seconds}" "${exit_code}"
	fi
}

cmd_verify() {
	local desired
	desired="$(compute_desired_spec)"

	if [[ -z "${OPT_CHECKPOINTS:-}" ]]; then
		verify_checkpoint_pass "${desired}" "0s" 0 0 0 || return $?
		if [[ "${OPT_JSON}" == "true" ]]; then
			printf '%s\n' "${LAST_VERIFY_PASS_JSON}"
		else
			printf 'PASS: verified agentelegraph-e2e (run-id: %s, backend: %s, scenario: %s, nonce: %s)\n' \
				"${OPT_RUN_ID}" "${OPT_BACKEND}" "${OPT_SCENARIO}" "$(jq --raw-output '.nonce' <<<"${LAST_VERIFY_PASS_JSON}")"
			printf '  mcp_tools:      %s\n' "$(jq --raw-output '.mcp_tools | join(", ")' <<<"${LAST_VERIFY_PASS_JSON}")"
			printf '  sessions:       %s\n' "$(jq --raw-output '.sessions_count' <<<"${LAST_VERIFY_PASS_JSON}")"
			printf '  message_counts: delivered=%s revoked=%s pending=%s\n' \
				"$(jq --raw-output '.message_counts.delivered' <<<"${LAST_VERIFY_PASS_JSON}")" \
				"$(jq --raw-output '.message_counts.revoked' <<<"${LAST_VERIFY_PASS_JSON}")" \
				"$(jq --raw-output '.message_counts.pending' <<<"${LAST_VERIFY_PASS_JSON}")"
		fi
		return 0
	fi

	local cp_labels=() cp_seconds=() cp_row
	while IFS= read -r cp_row; do
		cp_labels+=("$(jq --raw-output '.label' <<<"${cp_row}")")
		cp_seconds+=("$(jq --raw-output '.seconds' <<<"${cp_row}")")
	done < <(jq --compact-output '.checkpoints[]' <<<"${desired}")

	local total_cp="${#cp_labels[@]}"
	local total_passes=$((total_cp + 1))
	local passed=0 rc=0 t0 elapsed

	verify_checkpoint_pass "${desired}" "0s" 0 "${total_cp}" 0 || rc=$?
	if [[ ${rc} -ne 0 ]]; then
		emit_checkpoint_event "fail" "0s" 0 "${total_cp}" 0 "${rc}"
		emit_soak_summary "fail" "${passed}" "${total_passes}" 0 "${rc}"
		return "${rc}"
	fi
	t0="$(date +%s)"
	passed=1
	emit_checkpoint_event "pass" "0s" 0 "${total_cp}" 0 0

	local cp_idx label target_secs display_idx
	for ((cp_idx = 0; cp_idx < total_cp; cp_idx++)); do
		label="${cp_labels[$cp_idx]}"
		target_secs="${cp_seconds[$cp_idx]}"
		display_idx=$((cp_idx + 1))
		rc=0

		wait_until_checkpoint "${desired}" "${t0}" "${target_secs}" "${label}" || rc=$?
		elapsed=$(($(date +%s) - t0))
		if [[ ${rc} -eq 0 ]]; then
			verify_checkpoint_pass "${desired}" "${label}" "${display_idx}" "${total_cp}" "${elapsed}" || rc=$?
			elapsed=$(($(date +%s) - t0))
		fi
		if [[ ${rc} -ne 0 ]]; then
			emit_checkpoint_event "fail" "${label}" "${display_idx}" "${total_cp}" "${elapsed}" "${rc}"
			emit_soak_summary "fail" "${passed}" "${total_passes}" "${elapsed}" "${rc}"
			return "${rc}"
		fi
		passed=$((passed + 1))
		emit_checkpoint_event "pass" "${label}" "${display_idx}" "${total_cp}" "${elapsed}" 0
	done

	elapsed=$(($(date +%s) - t0))
	emit_soak_summary "pass" "${passed}" "${total_passes}" "${elapsed}" 0
	return 0
}
