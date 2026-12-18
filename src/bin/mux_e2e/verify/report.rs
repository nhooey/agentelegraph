use std::time::Duration;

use serde_json::{Value, json};

use crate::cli::{DriverError, RunConfig};
use crate::state::{PeerStartupTiming, to_compact_json};

use super::VerifyPassReport;

fn format_ms_u64(ms: u64) -> String {
    format!("{ms} ms")
}

fn format_opt_ms_u64(ms: Option<u64>) -> String {
    ms.map_or_else(|| "-".to_owned(), format_ms_u64)
}

fn format_opt_ms_i64(ms: Option<i64>) -> String {
    ms.map_or_else(|| "-".to_owned(), |v| format!("{v} ms"))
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

    let header_cells: Vec<String> = headers.iter().map(|h| (*h).to_owned()).collect();
    let separator_cells: Vec<String> = widths.iter().map(|&w| "-".repeat(w)).collect();

    std::iter::once(format_row(&header_cells))
        .chain(std::iter::once(format_row(&separator_cells)))
        .chain(rows.iter().map(|row| format_row(row)))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn format_benchmark_summary(
    report: &VerifyPassReport,
    total_run_ms: Option<u64>,
    total_apply_ms: Option<u64>,
    peer_startup: &[PeerStartupTiming],
) -> String {
    let workflows_csv = report
        .workflows
        .iter()
        .map(|w| w.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let mut sections = Vec::new();

    let mut summary_lines = vec![format!(
        "Benchmark Summary (run-id: {}, backend: {}, scenario: {}, transport: {}, workflows: {workflows_csv})",
        report.run_id,
        report.backend.as_str(),
        report.scenario.as_str(),
        report.transport.as_str(),
    )];
    if let Some(run_ms) = total_run_ms {
        summary_lines.push(format!("  Total run:    {:>9}", format_ms_u64(run_ms)));
    }
    if let Some(apply_ms) = total_apply_ms {
        summary_lines.push(format!("  Apply:        {:>9}", format_ms_u64(apply_ms)));
    }
    summary_lines.push(format!(
        "  Verify:       {:>9}",
        format_ms_u64(report.timings.total_verify_ms)
    ));
    summary_lines.push(format!(
        "  MCP probe:    {:>9}",
        format_ms_u64(report.timings.mcp_probe_ms)
    ));
    if let Some(revoke_ms) = report.timings.revoke_ms {
        summary_lines.push(format!("  Revoke:       {:>9}", format_ms_u64(revoke_ms)));
    }
    sections.push(summary_lines.join("\n"));

    if !peer_startup.is_empty() {
        let rows: Vec<Vec<String>> = peer_startup
            .iter()
            .map(|p| {
                vec![
                    p.role.clone(),
                    p.harness.as_str().to_owned(),
                    p.session_id.clone(),
                    format_ms_u64(p.pane_spawn_ms),
                    format_ms_u64(p.registered_ms),
                    format_opt_ms_u64(p.listener_parked_ms),
                ]
            })
            .collect();
        let table = render_table(
            &[
                "Role",
                "Harness",
                "Session",
                "Pane Spawn",
                "Registered",
                "Listener Parked",
            ],
            &rows,
            &[false, false, false, true, true, true],
        );
        sections.push(format!("Peer Startup\n{table}"));
    }

    if !report.timings.tools_audit_ms.is_empty() {
        let rows: Vec<Vec<String>> = report
            .timings
            .tools_audit_ms
            .iter()
            .map(|(role, ms)| vec![role.clone(), format_ms_u64(*ms)])
            .collect();
        let table = render_table(&["Role", "Audit Time"], &rows, &[false, true]);
        sections.push(format!("Tools Audit\n{table}"));
    }

    if !report.timings.round_trips.is_empty() {
        let rows: Vec<Vec<String>> = report
            .timings
            .round_trips
            .iter()
            .map(|rt| {
                vec![
                    format!("{} -> {}", rt.from_role, rt.to_role),
                    format_ms_u64(rt.total_ms),
                    format_opt_ms_i64(rt.ping_broker_delivery_ms),
                    format_opt_ms_i64(rt.pong_broker_delivery_ms),
                    format_opt_ms_i64(rt.turn_around_ms),
                ]
            })
            .collect();
        let table = render_table(
            &[
                "Route",
                "Total",
                "Ping Delivery",
                "Pong Delivery",
                "Turn-Around",
            ],
            &rows,
            &[false, true, true, true, true],
        );
        sections.push(format!("Core Round-Trips\n{table}"));
    }

    if let Some(ref sync) = report.timings.sync_reply {
        let rows = vec![vec![
            format!("{} -> {}", sync.from_role, sync.to_role),
            format_ms_u64(sync.total_ms),
            format_opt_ms_i64(sync.ping_broker_delivery_ms),
            format_opt_ms_i64(sync.pong_broker_delivery_ms),
            if sync.listener_preserved { "yes" } else { "no" }.to_owned(),
        ]];
        let table = render_table(
            &[
                "Route",
                "Total",
                "Ping Delivery",
                "Pong Delivery",
                "Listener Preserved",
            ],
            &rows,
            &[false, true, true, true, false],
        );
        sections.push(format!("Sync-Reply\n{table}"));
    }

    if let Some(ref restart) = report.timings.broker_restart {
        let rows = vec![vec![
            format_ms_u64(restart.broker_restart_ms),
            format_ms_u64(restart.post_restart_round_trip_ms),
            restart.sessions_preserved.to_string(),
            format_opt_ms_i64(restart.ping_broker_delivery_ms),
            format_opt_ms_i64(restart.pong_broker_delivery_ms),
        ]];
        let table = render_table(
            &[
                "Broker Restart",
                "Post-Restart RT",
                "Sessions",
                "Ping Delivery",
                "Pong Delivery",
            ],
            &rows,
            &[true, true, true, true, true],
        );
        sections.push(format!("Broker Restart\n{table}"));
    }

    if !report.timings.continue_resume.is_empty() {
        let rows: Vec<Vec<String>> = report
            .timings
            .continue_resume
            .iter()
            .map(|row| {
                let (status, detail) = match row.skipped_reason.as_deref() {
                    Some(reason) => ("skipped".to_owned(), reason.to_owned()),
                    None => (
                        if row.session_id_preserved == Some(true) {
                            "ok".to_owned()
                        } else {
                            "fail".to_owned()
                        },
                        "-".to_owned(),
                    ),
                };
                vec![
                    row.role.clone(),
                    row.harness.as_str().to_owned(),
                    status,
                    format_opt_ms_u64(row.exit_ms),
                    format_opt_ms_u64(row.relaunch_registered_ms),
                    format_opt_ms_u64(row.relaunch_listener_ms),
                    format_opt_ms_u64(row.post_resume_round_trip_ms),
                    detail,
                ]
            })
            .collect();
        let table = render_table(
            &[
                "Role",
                "Harness",
                "Status",
                "Exit",
                "Re-Register",
                "Listener",
                "Post-Resume RT",
                "Detail",
            ],
            &rows,
            &[false, false, false, true, true, true, true, false],
        );
        sections.push(format!("Continue Resume\n{table}"));
    }

    format!("{}\n", sections.join("\n\n"))
}

pub(crate) fn emit_checkpoint_pass_event(
    cfg: &RunConfig,
    report: &VerifyPassReport,
) -> Result<(), DriverError> {
    if cfg.json {
        let mut val = serde_json::to_value(report)
            .map_err(|err| DriverError::Runtime(format!("serialize checkpoint event: {err}")))?;
        if let Value::Object(ref mut map) = val {
            map.insert("event".to_owned(), Value::String("checkpoint".to_owned()));
            map.insert("status".to_owned(), Value::String("pass".to_owned()));
        }
        println!("{}", to_compact_json(&val)?);
        return Ok(());
    }

    if report.index == 0 {
        println!(
            "[PASS t+{}] checkpoint {}/{} (initial): nonce={} peers={} pairs={} delivered={} revoked={} verify_ms={}",
            report.checkpoint,
            report.index,
            report.total,
            report.nonce,
            report.peers_verified,
            report.pairs_verified,
            report.message_counts.delivered,
            report.message_counts.revoked,
            report.timings.total_verify_ms
        );
    } else {
        println!(
            "[PASS t+{}] checkpoint {}/{} (elapsed={}s): nonce={} peers={} pairs={} delivered={} revoked={} verify_ms={}",
            report.checkpoint,
            report.index,
            report.total,
            report.elapsed_seconds,
            report.nonce,
            report.peers_verified,
            report.pairs_verified,
            report.message_counts.delivered,
            report.message_counts.revoked,
            report.timings.total_verify_ms
        );
    }
    Ok(())
}

pub(crate) fn emit_checkpoint_fail_event(
    cfg: &RunConfig,
    checkpoint_label: &str,
    checkpoint_index: usize,
    total_checkpoints: usize,
    elapsed: Duration,
    exit_code: u8,
) -> Result<(), DriverError> {
    let elapsed_seconds = elapsed.as_secs();
    let elapsed_millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    if cfg.json {
        let payload = json!({
            "event": "checkpoint",
            "status": "fail",
            "ok": false,
            "run_id": cfg.run_id,
            "backend": cfg.backend,
            "scenario": cfg.scenario,
            "checkpoint": checkpoint_label,
            "index": checkpoint_index,
            "total": total_checkpoints,
            "elapsed_seconds": elapsed_seconds,
            "elapsed_millis": elapsed_millis,
            "exit_code": exit_code
        });
        println!("{}", to_compact_json(&payload)?);
        return Ok(());
    }

    if checkpoint_index == 0 {
        println!(
            "[FAIL t+{checkpoint_label}] checkpoint {checkpoint_index}/{total_checkpoints} (initial): exit_code={exit_code}"
        );
    } else {
        println!(
            "[FAIL t+{checkpoint_label}] checkpoint {checkpoint_index}/{total_checkpoints} (elapsed={elapsed_seconds}s): exit_code={exit_code}"
        );
    }
    Ok(())
}

pub(crate) fn emit_soak_summary(
    cfg: &RunConfig,
    passed: bool,
    passed_count: usize,
    total_count: usize,
    elapsed: Duration,
    exit_code: u8,
) -> Result<(), DriverError> {
    let status = if passed { "pass" } else { "fail" };
    let elapsed_seconds = elapsed.as_secs();
    let elapsed_millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    if cfg.json {
        let payload = json!({
            "event": "summary",
            "status": status,
            "ok": exit_code == 0,
            "exit_code": exit_code,
            "run_id": cfg.run_id,
            "backend": cfg.backend,
            "scenario": cfg.scenario,
            "checkpoints_passed": passed_count,
            "checkpoints_total": total_count,
            "elapsed_seconds": elapsed_seconds,
            "elapsed_millis": elapsed_millis
        });
        println!("{}", to_compact_json(&payload)?);
        return Ok(());
    }

    if passed {
        println!(
            "PASS: verified agentelegraph-e2e soak (run-id: {}, backend: {}, scenario: {}, checkpoints: {passed_count}/{total_count}, elapsed: {elapsed_seconds}s)",
            cfg.run_id,
            cfg.backend.as_str(),
            cfg.scenario.as_str()
        );
    } else {
        println!(
            "FAIL: agentelegraph-e2e soak failed (run-id: {}, checkpoints_passed: {passed_count}/{total_count}, elapsed: {elapsed_seconds}s, exit_code: {exit_code})",
            cfg.run_id
        );
    }
    Ok(())
}

pub(crate) fn print_verify_human_report(
    cfg: &RunConfig,
    report: &VerifyPassReport,
    total_run_ms: Option<u64>,
    total_apply_ms: Option<u64>,
    peer_startup: &[PeerStartupTiming],
) {
    println!(
        "PASS: verified agentelegraph-e2e (run-id: {}, backend: {}, scenario: {}, transport: {}, nonce: {})",
        cfg.run_id,
        cfg.backend.as_str(),
        cfg.scenario.as_str(),
        cfg.transport.as_str(),
        report.nonce
    );
    println!("  mcp_tools:      {}", report.mcp_tools.join(", "));
    println!("  sessions:       {}", report.sessions_count);
    println!(
        "  message_counts: delivered={} revoked={} pending={}",
        report.message_counts.delivered,
        report.message_counts.revoked,
        report.message_counts.pending
    );
    println!();
    print!(
        "{}",
        format_benchmark_summary(report, total_run_ms, total_apply_ms, peer_startup)
    );
}
