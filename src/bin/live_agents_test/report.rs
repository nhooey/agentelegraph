//! Benchmark aggregation and table rendering for `agentelegraph-live-test`.

use std::collections::BTreeMap;

use agentelegraph::core::Harness;
use serde::Serialize;

use crate::prompts::test_session_id;
use crate::runner::{AgentRole, AgentRunOutput};
use crate::telemetry::{StoredMessageRow, StoredSessionRow};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AgentBenchmark {
    pub(crate) agent: String,
    pub(crate) session_id: String,
    pub(crate) vendor: String,
    pub(crate) role: AgentRole,
    pub(crate) spawn_epoch_ms: i64,
    pub(crate) registered_at_ms: i64,
    pub(crate) registration_ms: i64,
    pub(crate) exit_epoch_ms: i64,
    pub(crate) wall_ms: u64,
    pub(crate) exit_code: Option<i32>,
    pub(crate) success: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct HopBenchmark {
    pub(crate) hop_index: usize,
    pub(crate) from_session: String,
    pub(crate) to_session: String,
    pub(crate) message_id: i64,
    pub(crate) created_at_ms: i64,
    pub(crate) delivered_at_ms: i64,
    pub(crate) broker_delivery_ms: i64,
    pub(crate) hop_turn_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ContinueResumeBenchmark {
    pub(crate) agent: String,
    pub(crate) session_id: String,
    pub(crate) supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) skipped_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) relaunch_register_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) wall_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) session_id_preserved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) exit_code: Option<i32>,
    pub(crate) success: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BenchmarkReport {
    pub(crate) nonce: String,
    pub(crate) broker_startup_ms: u64,
    pub(crate) peer_registration_phase_ms: u64,
    pub(crate) ring_round_trip_ms: Option<i64>,
    pub(crate) total_wall_ms: u64,
    pub(crate) agents: Vec<AgentBenchmark>,
    pub(crate) hops: Vec<HopBenchmark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) continue_resume: Vec<ContinueResumeBenchmark>,
}

pub(crate) struct BenchmarkInputs<'a> {
    pub(crate) nonce: &'a str,
    pub(crate) agents_order: &'a [Harness],
    pub(crate) broker_startup_ms: u64,
    pub(crate) peer_registration_phase_ms: u64,
    pub(crate) total_wall_ms: u64,
    pub(crate) run_outputs: &'a [AgentRunOutput],
    pub(crate) sessions: &'a [StoredSessionRow],
    pub(crate) messages: &'a [StoredMessageRow],
    pub(crate) continue_resume: &'a [ContinueResumeBenchmark],
}

pub(crate) fn build_benchmark_report(
    inputs: &BenchmarkInputs<'_>,
) -> Result<BenchmarkReport, String> {
    let BenchmarkInputs {
        nonce,
        agents_order,
        broker_startup_ms,
        peer_registration_phase_ms,
        total_wall_ms,
        run_outputs,
        sessions,
        messages,
        continue_resume,
    } = *inputs;
    let session_by_id: BTreeMap<&str, &StoredSessionRow> = sessions
        .iter()
        .map(|row| (row.session_id.as_str(), row))
        .collect();
    let output_by_harness: BTreeMap<Harness, &AgentRunOutput> = run_outputs
        .iter()
        .map(|output| (output.harness, output))
        .collect();

    let agents = agents_order
        .iter()
        .map(|&harness| {
            let session_id = test_session_id(harness);
            let session = session_by_id
                .get(session_id)
                .ok_or_else(|| format!("missing registered session {session_id:?}"))?;
            let output = output_by_harness.get(&harness).ok_or_else(|| {
                format!("missing run timing for agent {:?}", harness.binary_name())
            })?;
            Ok(AgentBenchmark {
                agent: harness.binary_name().to_string(),
                session_id: session.session_id.clone(),
                vendor: session.vendor.clone(),
                role: output.role,
                spawn_epoch_ms: output.spawn_epoch_ms,
                registered_at_ms: session.registered_at_ms,
                registration_ms: session
                    .registered_at_ms
                    .saturating_sub(output.spawn_epoch_ms),
                exit_epoch_ms: output.exit_epoch_ms,
                wall_ms: output.wall_ms,
                exit_code: output.exit_code,
                success: output.success,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;

    let hops = (0..agents_order.len())
        .try_fold(
            (Vec::with_capacity(agents_order.len()), Option::<i64>::None),
            |(mut acc, prev_delivered_at_ms), idx| {
                let from = test_session_id(agents_order[idx]);
                let to = test_session_id(agents_order[(idx + 1) % agents_order.len()]);
                let matched = messages.iter().find(|msg| {
                    msg.from_session == from
                        && msg.to_session == to
                        && msg.body.contains(nonce)
                        && msg.delivery_state == "delivered"
                        && msg.delivered_at_ms.is_some()
                });
                let msg = matched.ok_or_else(|| {
                    format!(
                        "missing delivered hop {from:?} -> {to:?} containing nonce {nonce:?}; recorded messages: {messages:?}"
                    )
                })?;
                let delivered_at_ms = msg.delivered_at_ms.ok_or_else(|| {
                    format!("hop {from:?} -> {to:?} is missing delivered_at_ms")
                })?;
                let broker_delivery_ms = delivered_at_ms.saturating_sub(msg.created_at_ms);
                let hop_turn_ms =
                    prev_delivered_at_ms.map(|prev| msg.created_at_ms.saturating_sub(prev));
                acc.push(HopBenchmark {
                    hop_index: idx + 1,
                    from_session: from.to_string(),
                    to_session: to.to_string(),
                    message_id: msg.id,
                    created_at_ms: msg.created_at_ms,
                    delivered_at_ms,
                    broker_delivery_ms,
                    hop_turn_ms,
                });
                Ok::<_, String>((acc, Some(delivered_at_ms)))
            },
        )?
        .0;

    let ring_round_trip_ms = hops
        .first()
        .zip(hops.last())
        .map(|(first, last)| last.delivered_at_ms.saturating_sub(first.created_at_ms));

    Ok(BenchmarkReport {
        nonce: nonce.to_string(),
        broker_startup_ms,
        peer_registration_phase_ms,
        ring_round_trip_ms,
        total_wall_ms,
        agents,
        hops,
        continue_resume: continue_resume.to_vec(),
    })
}

fn format_ms_i64(ms: i64) -> String {
    format!("{ms} ms")
}

fn format_ms_u64(ms: u64) -> String {
    format!("{ms} ms")
}

fn format_optional_ms(ms: Option<i64>) -> String {
    ms.map_or_else(|| "-".to_string(), format_ms_i64)
}

fn format_optional_u64_ms(ms: Option<u64>) -> String {
    ms.map_or_else(|| "-".to_string(), format_ms_u64)
}

fn render_table(headers: &[&str], rows: &[Vec<String>], right_align: &[bool]) -> String {
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(col, header)| {
            rows.iter()
                .filter_map(|row| row.get(col))
                .map(String::len)
                .fold(header.len(), usize::max)
        })
        .collect();

    let format_row = |cells: &[String]| -> String {
        cells
            .iter()
            .enumerate()
            .map(|(col, cell)| {
                let width = widths.get(col).copied().unwrap_or(0);
                if right_align.get(col).copied().unwrap_or(false) {
                    format!("{cell:>width$}")
                } else {
                    format!("{cell:<width$}")
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
    };

    let header_cells: Vec<String> = headers.iter().map(|h| (*h).to_string()).collect();
    let separator_cells: Vec<String> = widths.iter().map(|&w| "-".repeat(w)).collect();

    std::iter::once(format_row(&header_cells))
        .chain(std::iter::once(format_row(&separator_cells)))
        .chain(rows.iter().map(|row| format_row(row)))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn format_benchmark_tables(report: &BenchmarkReport) -> String {
    let agent_rows: Vec<Vec<String>> = report
        .agents
        .iter()
        .map(|agent| {
            vec![
                agent.agent.clone(),
                agent.role.label().to_string(),
                agent.session_id.clone(),
                format_ms_i64(agent.registration_ms),
                format_ms_u64(agent.wall_ms),
                agent
                    .exit_code
                    .map_or_else(|| "-".to_string(), |code| code.to_string()),
            ]
        })
        .collect();

    let agents_table = render_table(
        &["Agent", "Role", "Session", "Register", "Wall Time", "Exit"],
        &agent_rows,
        &[false, false, false, true, true, true],
    );

    let hop_rows: Vec<Vec<String>> = report
        .hops
        .iter()
        .map(|hop| {
            vec![
                hop.hop_index.to_string(),
                format!("{} -> {}", hop.from_session, hop.to_session),
                format_ms_i64(hop.broker_delivery_ms),
                format_optional_ms(hop.hop_turn_ms),
            ]
        })
        .collect();

    let hops_table = render_table(
        &["Hop", "Route", "Broker Delivery", "Agent Turn"],
        &hop_rows,
        &[true, false, true, true],
    );

    let continue_section = if report.continue_resume.is_empty() {
        String::new()
    } else {
        let continue_rows: Vec<Vec<String>> = report
            .continue_resume
            .iter()
            .map(|row| {
                let (status, detail) = match row.skipped_reason.as_deref() {
                    Some(reason) => ("skipped".to_string(), reason.to_string()),
                    None => (
                        if row.success { "ok" } else { "fail" }.to_string(),
                        "-".to_string(),
                    ),
                };
                let preserved = match row.session_id_preserved {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "-",
                };
                vec![
                    row.agent.clone(),
                    row.session_id.clone(),
                    status,
                    format_optional_ms(row.relaunch_register_ms),
                    format_optional_u64_ms(row.wall_ms),
                    preserved.to_string(),
                    detail,
                ]
            })
            .collect();
        let continue_table = render_table(
            &[
                "Agent",
                "Session",
                "Status",
                "Re-Register",
                "Wall Time",
                "Preserved",
                "Detail",
            ],
            &continue_rows,
            &[false, false, false, true, true, false, false],
        );
        format!("\nContinue / Resume Timings\n{continue_table}\n")
    };

    format!(
        "Benchmark Summary (nonce: {})\n\
         \x20 Broker startup:          {:>9}\n\
         \x20 Peer registration phase: {:>9}\n\
         \x20 Ring round-trip:         {:>9}\n\
         \x20 Total wall time:         {:>9}\n\
         \n\
         Per-Agent Timings\n\
         {agents_table}\n\
         \n\
         Ring Relay Hops\n\
         {hops_table}\n\
         {continue_section}",
        report.nonce,
        format_ms_u64(report.broker_startup_ms),
        format_ms_u64(report.peer_registration_phase_ms),
        format_optional_ms(report.ring_round_trip_ms),
        format_ms_u64(report.total_wall_ms),
    )
}
