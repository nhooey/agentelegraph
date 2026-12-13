use std::path::Path;
use std::time::Duration;

use agentelegraph::client::BrokerClient;
use agentelegraph::protocol::http::CancelTarget;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::cli::{Backend, DriverError, EXIT_FAIL, EXIT_OK, RunConfig};
use crate::mux_cmux;
use crate::mux_tmux;
use crate::reconcile::{cmd_apply, execute_apply};
use crate::state::{
    build_plan, compute_desired_spec, observe_state, pid_is_alive, read_broker_port, read_pid_file,
    read_process_cmdline, render_plan_human, to_pretty_json, value_to_pretty_json,
};
use crate::verify::{cmd_verify, emit_soak_summary, execute_verify_single};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TeardownReport {
    pub(crate) ok: bool,
    pub(crate) run_id: String,
    pub(crate) backend: Backend,
    pub(crate) run_dir: String,
    pub(crate) waiters_cancelled: bool,
    pub(crate) mux_torn_down: bool,
    pub(crate) run_dir_removed: bool,
    pub(crate) keep_temp: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TeardownDryRunReport {
    dry_run: bool,
    run_id: String,
    backend: Backend,
    would_cancel_waiters_port: Option<u16>,
    would_stop_pids_in: String,
    would_teardown_mux: bool,
    would_remove_run_dir: bool,
}

fn send_signal_to_pid(pid: u32, force: bool) {
    #[cfg(unix)]
    {
        let Ok(raw_pid) = i32::try_from(pid) else {
            return;
        };
        let Some(rpid) = rustix::process::Pid::from_raw(raw_pid) else {
            return;
        };
        let sig = if force {
            rustix::process::Signal::KILL
        } else {
            rustix::process::Signal::TERM
        };
        let _ = rustix::process::kill_process(rpid, sig);
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, force);
    }
}

async fn terminate_recorded_pid(cfg: &RunConfig, pid_file: &Path) {
    let Some(pid) = read_pid_file(pid_file) else {
        return;
    };
    let needle = format!("agentelegraph-e2e-{}", cfg.run_id);

    if let Some(cmdline) = read_process_cmdline(pid) {
        if !cmdline.contains(&needle) {
            cfg.log_info(&format!(
                "[teardown] skipping PID {pid}: command does not belong to {}",
                cfg.run_id
            ));
            return;
        }
    } else if !pid_is_alive(pid) {
        return;
    }

    send_signal_to_pid(pid, false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while pid_is_alive(pid) {
        if Instant::now() >= deadline {
            let should_kill = match read_process_cmdline(pid) {
                Some(cmdline) => cmdline.contains(&needle),
                None => true,
            };
            if should_kill {
                send_signal_to_pid(pid, true);
            }
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub(crate) async fn execute_teardown(cfg: &RunConfig) -> Result<TeardownReport, DriverError> {
    let port = read_broker_port(&cfg.run_dir);
    let mut waiters_cancelled = false;

    if let Some(port) = port
        && let Ok(client) =
            BrokerClient::from_base_url(format!("http://127.0.0.1:{port}"), Duration::from_secs(2))
        && let Ok(resp) = client.cancel_waiters(&CancelTarget::All).await
        && resp.is_success()
    {
        waiters_cancelled = true;
    }

    let pids_dir = cfg.run_dir.join("pids");
    if let Ok(entries) = std::fs::read_dir(&pids_dir) {
        let mut pid_files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("pid"))
            .collect();
        pid_files.sort();
        for pid_file in pid_files {
            terminate_recorded_pid(cfg, &pid_file).await;
        }
    }

    match cfg.backend {
        Backend::Tmux => mux_tmux::teardown_run(&cfg.run_id).await?,
        Backend::Cmux => mux_cmux::teardown_run(&cfg.run_id, &cfg.run_dir)?,
    }

    let mut run_dir_removed = false;
    if !cfg.keep_temp && cfg.run_dir.is_dir() {
        let expected_name = format!("agentelegraph-e2e-{}", cfg.run_id);
        let dir_name_matches =
            cfg.run_dir.file_name().and_then(|n| n.to_str()) == Some(expected_name.as_str());
        if dir_name_matches {
            std::fs::remove_dir_all(&cfg.run_dir).map_err(|err| {
                DriverError::Runtime(format!(
                    "failed to remove run_dir {}: {err}",
                    cfg.run_dir.display()
                ))
            })?;
            run_dir_removed = true;
        } else {
            return Err(DriverError::Runtime(format!(
                "refusing to delete unexpected run_dir path: {}",
                cfg.run_dir.display()
            )));
        }
    }

    Ok(TeardownReport {
        ok: true,
        run_id: cfg.run_id.clone(),
        backend: cfg.backend,
        run_dir: cfg.run_dir.display().to_string(),
        waiters_cancelled,
        mux_torn_down: true,
        run_dir_removed,
        keep_temp: cfg.keep_temp,
    })
}

pub(crate) async fn cmd_teardown(cfg: &RunConfig) -> Result<u8, DriverError> {
    let port = read_broker_port(&cfg.run_dir);
    if cfg.dry_run {
        let dry = TeardownDryRunReport {
            dry_run: true,
            run_id: cfg.run_id.clone(),
            backend: cfg.backend,
            would_cancel_waiters_port: port,
            would_stop_pids_in: cfg.run_dir.join("pids").display().to_string(),
            would_teardown_mux: true,
            would_remove_run_dir: !cfg.keep_temp,
        };
        if cfg.json {
            println!("{}", to_pretty_json(&dry)?);
        } else {
            println!(
                "Teardown dry-run: run_id={} backend={} run_dir={} keep_temp={}",
                cfg.run_id,
                cfg.backend.as_str(),
                cfg.run_dir.display(),
                cfg.keep_temp
            );
        }
        return Ok(EXIT_OK);
    }

    let report = execute_teardown(cfg).await?;
    if cfg.json {
        println!("{}", to_pretty_json(&report)?);
    } else {
        println!(
            "Teardown complete: run-id={} backend={} removed_run_dir={}",
            cfg.run_id,
            cfg.backend.as_str(),
            report.run_dir_removed
        );
    }
    Ok(EXIT_OK)
}

async fn wait_termination_signal() {
    #[cfg(unix)]
    {
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    let _ = s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub(crate) async fn cmd_run(cfg: &RunConfig, resolved_broker_bin: &str) -> Result<u8, DriverError> {
    if cfg.dry_run {
        let desired = compute_desired_spec(cfg, resolved_broker_bin);
        let obs = observe_state(cfg, &desired).await;
        let plan = build_plan(&desired, &obs);
        if cfg.json {
            println!("{}", to_pretty_json(&plan)?);
        } else {
            print!("{}", render_plan_human(&plan, &cfg.checkpoints_raw));
        }
        return Ok(EXIT_OK);
    }

    if cfg.json && !cfg.checkpoints.is_empty() {
        let work = async {
            let mut rc = match execute_apply(cfg, resolved_broker_bin).await {
                Ok((_, code)) => code,
                Err(err) => {
                    eprintln!("error: {err}");
                    err.exit_code()
                }
            };
            if rc == EXIT_OK {
                match cmd_verify(cfg, resolved_broker_bin).await {
                    Ok(code) => rc = code,
                    Err(err) => {
                        eprintln!("error: {err}");
                        rc = err.exit_code();
                    }
                }
            } else {
                let _ = emit_soak_summary(cfg, false, 0, 0, Duration::ZERO, rc);
            }
            rc
        };

        let rc = tokio::select! {
            code = work => code,
            _ = wait_termination_signal() => EXIT_FAIL,
        };
        let _ = execute_teardown(cfg).await;
        return Ok(rc);
    }

    if cfg.json {
        let work = async {
            let desired = compute_desired_spec(cfg, resolved_broker_bin);
            let obs = observe_state(cfg, &desired).await;
            let plan = build_plan(&desired, &obs);
            let plan_val = serde_json::to_value(&plan).unwrap_or(Value::Null);

            let mut apply_val = Value::Null;
            let mut verify_val = Value::Null;

            let mut rc = match execute_apply(cfg, resolved_broker_bin).await {
                Ok((report, code)) => {
                    apply_val = serde_json::to_value(&report).unwrap_or(Value::Null);
                    code
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    err.exit_code()
                }
            };

            if rc == EXIT_OK {
                match execute_verify_single(cfg, resolved_broker_bin).await {
                    Ok(report) => {
                        verify_val = serde_json::to_value(&report).unwrap_or(Value::Null);
                    }
                    Err(err) => {
                        eprintln!("error: {err}");
                        rc = err.exit_code();
                    }
                }
            }

            (rc, plan_val, apply_val, verify_val)
        };

        let (rc, plan_val, apply_val, verify_val) = tokio::select! {
            res = work => res,
            _ = wait_termination_signal() => (EXIT_FAIL, Value::Null, Value::Null, Value::Null),
        };

        let td_val = match execute_teardown(cfg).await {
            Ok(report) => serde_json::to_value(&report).unwrap_or(Value::Null),
            Err(_) => Value::Null,
        };

        let combined = json!({
            "ok": rc == EXIT_OK,
            "exit_code": rc,
            "run_id": cfg.run_id,
            "backend": cfg.backend,
            "scenario": cfg.scenario,
            "plan": plan_val,
            "apply": apply_val,
            "verify": verify_val,
            "teardown": td_val
        });
        println!("{}", value_to_pretty_json(&combined)?);
        return Ok(rc);
    }

    let work = async {
        let desired = compute_desired_spec(cfg, resolved_broker_bin);
        let obs = observe_state(cfg, &desired).await;
        let plan = build_plan(&desired, &obs);
        print!("{}", render_plan_human(&plan, &cfg.checkpoints_raw));

        let mut rc = match cmd_apply(cfg, resolved_broker_bin).await {
            Ok(code) => code,
            Err(err) => {
                eprintln!("error: {err}");
                err.exit_code()
            }
        };
        if rc == EXIT_OK {
            rc = match cmd_verify(cfg, resolved_broker_bin).await {
                Ok(code) => code,
                Err(err) => {
                    eprintln!("error: {err}");
                    err.exit_code()
                }
            };
        }
        rc
    };

    let rc = tokio::select! {
        code = work => code,
        _ = wait_termination_signal() => EXIT_FAIL,
    };
    let _ = cmd_teardown(cfg).await;
    Ok(rc)
}
