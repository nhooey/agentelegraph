#!/usr/bin/env bash
# End-to-end verification helpers and `verify` command for agentelegraph-mux-e2e.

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
