//! Desired state, live observation, and declarative reconciliation planning for `agentelegraph-mux-e2e`.

mod observe;
mod plan;
#[cfg(test)]
mod tests;
mod types;

pub(crate) use observe::{
    elapsed_ms, mux_observe_for, observe_state, pid_is_alive, query_active_sessions,
    query_sqlite_delivered_message_timing, query_sqlite_session_liveness, read_broker_port,
    read_pid_file, read_pid_state, read_process_cmdline, require_broker_bin_ready,
    resolve_broker_bin_optional, send_signal_to_pid, session_is_listening, to_compact_json,
    to_pretty_json, value_to_pretty_json,
};
pub(crate) use plan::{build_plan, compute_desired_spec, render_observe_human, render_plan_human};
pub(crate) use types::{
    DesiredPeerSpec, DesiredSpec, MessageCounts, MuxObservedState, MuxPane, MuxWindow, OpStatus,
    PaneLiveness, PeerStartupTiming, PlanSummary,
};
