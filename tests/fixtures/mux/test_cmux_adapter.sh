#!/usr/bin/env bash
# Integration test script exercising tools/lib/mux_cmux.sh against the fake cmux shim.
set -euo pipefail

: "${FAKE_BIN:?FAKE_BIN must be set}"
: "${LIB_DIR:?LIB_DIR must be set}"
: "${RUN_DIR:?RUN_DIR must be set}"
: "${LIVE_RUN_DIR:?LIVE_RUN_DIR must be set}"
: "${DEAD_PID:?DEAD_PID must be set}"

export PATH="${FAKE_BIN}:${PATH}"
# shellcheck disable=SC2034
OPT_RUN_ID="cmux-shim"
# shellcheck disable=SC2034
OPT_SCENARIO="mock"

# shellcheck disable=SC1091
source "${LIB_DIR}/mux_cmux.sh"

mux_init
obs_before="$(mux_observe)"
[[ "$(jq --raw-output '.session_exists' <<<"${obs_before}")" == "false" ]]

mux_ensure_session
mux_ensure_session # idempotent second call
mux_ensure_pane "broker" "${RUN_DIR}" /bin/echo broker
mux_ensure_pane "peer-alpha" "${RUN_DIR}" /bin/echo peer-alpha
mux_ensure_pane "peer-alpha" "${RUN_DIR}" /bin/echo peer-alpha # idempotent pane call

obs_during="$(mux_observe)"
[[ "$(jq --raw-output '.session_exists' <<<"${obs_during}")" == "true" ]]
[[ "$(jq --raw-output '.panes | length' <<<"${obs_during}")" == "2" ]]
[[ "$(jq --raw-output '.panes[0].title' <<<"${obs_during}")" == "agentelegraph-e2e (cmux-shim): broker" ]]
[[ "$(jq --raw-output '.panes[1].title' <<<"${obs_during}")" == "agentelegraph-e2e (cmux-shim): peer-alpha" ]]

# Dead-pane repair must respawn peer-alpha's existing surface instead of creating a duplicate pane.
mkdir --parents "${RUN_DIR}/pids"
printf '%s\n' "${DEAD_PID}" >"${RUN_DIR}/pids/peer-alpha.pid"
obs_dead="$(mux_observe)"
[[ "$(jq --raw-output '.panes[] | select(.role == "peer-alpha") | .alive' <<<"${obs_dead}")" == "false" ]]
mux_ensure_pane "peer-alpha" "${RUN_DIR}" /bin/echo peer-alpha-repaired
rm --force "${RUN_DIR}/pids/peer-alpha.pid"
obs_repaired="$(mux_observe)"
[[ "$(jq --raw-output '.panes | length' <<<"${obs_repaired}")" == "2" ]]

mux_send_line "peer-alpha" "ping"
screen="$(mux_capture_screen "peer-alpha")"
[[ "${screen}" == *"fake cmux screen"* ]]

mux_teardown_run
obs_after="$(mux_observe)"
[[ "$(jq --raw-output '.session_exists' <<<"${obs_after}")" == "false" ]]

# Live-created workspace must still be observed and torn down when OPT_SCENARIO defaults to mock,
# both with and without cmux-state.json.
# shellcheck disable=SC2034
OPT_RUN_ID="cmux-live-01"
# shellcheck disable=SC2034
OPT_SCENARIO="live"
RUN_DIR="${LIVE_RUN_DIR}"
mux_ensure_session
# shellcheck disable=SC2034
OPT_SCENARIO="mock"
obs_live_with_state="$(mux_observe)"
[[ "$(jq --raw-output '.session_exists' <<<"${obs_live_with_state}")" == "true" ]]
rm --force "${RUN_DIR}/cmux-state.json"
obs_live_without_state="$(mux_observe)"
[[ "$(jq --raw-output '.session_exists' <<<"${obs_live_without_state}")" == "true" ]]
mux_teardown_run
obs_live_after="$(mux_observe)"
[[ "$(jq --raw-output '.session_exists' <<<"${obs_live_after}")" == "false" ]]
printf 'CMUX_SHIM_OK\n'
