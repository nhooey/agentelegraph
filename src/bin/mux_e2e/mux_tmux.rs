use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use crate::cli::DriverError;
use crate::state::{MuxObservedState, MuxPane, MuxWindow, find_on_path};

pub(crate) fn socket_name(run_id: &str) -> String {
    format!("agentelegraph-e2e-{run_id}")
}

pub(crate) fn session_name(run_id: &str) -> String {
    format!("agentelegraph-e2e-{run_id}")
}

pub(crate) fn pane_title(run_id: &str, role: &str) -> String {
    format!("agentelegraph-e2e-{run_id}:{role}")
}

fn tmux_cmd(run_id: &str) -> Command {
    let socket = socket_name(run_id);
    let mut cmd = Command::new("tmux");
    cmd.env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .args(["-L", &socket, "-f", "/dev/null"]);
    cmd
}

fn run_tmux(run_id: &str, args: &[&str]) -> Result<Output, DriverError> {
    tmux_cmd(run_id)
        .args(args)
        .output()
        .map_err(|err| DriverError::Runtime(format!("failed to execute tmux: {err}")))
}

fn run_tmux_checked(run_id: &str, args: &[&str]) -> Result<String, DriverError> {
    let output = run_tmux(run_id, args)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(DriverError::Runtime(format!(
            "tmux {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn require_bin() -> Result<(), DriverError> {
    if find_on_path("tmux").is_none() {
        return Err(DriverError::Runtime(
            "tmux executable not found on PATH".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn parse_tmux_windows(raw: &str) -> Vec<MuxWindow> {
    raw.lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let parts: Vec<&str> = line.split("|@@|").collect();
            if parts.len() < 3 {
                return None;
            }
            Some(MuxWindow {
                id: parts[0].to_owned(),
                name: parts[1].to_owned(),
                pane_count: parts[2].parse::<u64>().unwrap_or(0),
            })
        })
        .collect()
}

pub(crate) fn parse_tmux_panes(raw: &str, prefix: &str) -> Vec<MuxPane> {
    raw.lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let parts: Vec<&str> = line.split("|@@|").collect();
            if parts.len() < 6 {
                return None;
            }
            let title = parts[5..].join("|@@|");
            let role = title
                .strip_prefix(prefix)
                .map_or_else(|| parts[1].to_owned(), str::to_owned);
            let alive = parts[3] == "0";
            let dead_status = if alive {
                None
            } else {
                parts[4].parse::<i32>().ok()
            };
            Some(MuxPane {
                pane_id: parts[0].to_owned(),
                window_name: parts[1].to_owned(),
                title,
                role,
                pid: parts[2].parse::<u32>().ok(),
                alive,
                dead_status,
            })
        })
        .collect()
}

pub(crate) fn observe(run_id: &str) -> MuxObservedState {
    let socket = socket_name(run_id);
    let session = session_name(run_id);
    let prefix = format!("agentelegraph-e2e-{run_id}:");

    let mut server_alive = false;
    let mut session_exists = false;
    let mut raw_windows = String::new();
    let mut raw_panes = String::new();

    if find_on_path("tmux").is_some()
        && let Ok(list_out) = run_tmux(run_id, &["list-sessions", "-F", "#{session_name}"])
        && list_out.status.success()
    {
        server_alive = true;
        let target = format!("={session}");
        if let Ok(has_out) = run_tmux(run_id, &["has-session", "-t", &target])
            && has_out.status.success()
        {
            session_exists = true;
            if let Ok(win_out) = run_tmux(
                run_id,
                &[
                    "list-windows",
                    "-t",
                    &target,
                    "-F",
                    "#{window_id}|@@|#{window_name}|@@|#{window_panes}",
                ],
            ) && win_out.status.success()
            {
                raw_windows = String::from_utf8_lossy(&win_out.stdout).into_owned();
            }
            if let Ok(pane_out) = run_tmux(
                run_id,
                &[
                    "list-panes",
                    "-s",
                    "-t",
                    &target,
                    "-F",
                    "#{pane_id}|@@|#{window_name}|@@|#{pane_pid}|@@|#{pane_dead}|@@|#{pane_dead_status}|@@|#{pane_title}",
                ],
            ) && pane_out.status.success()
            {
                raw_panes = String::from_utf8_lossy(&pane_out.stdout).into_owned();
            }
        }
    }

    MuxObservedState {
        backend: "tmux".to_owned(),
        target: socket,
        server_alive,
        session_name: session,
        session_exists,
        windows: parse_tmux_windows(&raw_windows),
        panes: parse_tmux_panes(&raw_panes, &prefix),
    }
}

pub(crate) fn ensure_session(run_id: &str, run_dir: &Path) -> Result<(), DriverError> {
    require_bin()?;
    let session = session_name(run_id);
    let target = format!("={session}");
    if let Ok(out) = run_tmux(run_id, &["has-session", "-t", &target])
        && out.status.success()
    {
        return Ok(());
    }
    let cat_bin = find_on_path("cat")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "/bin/cat".to_owned());
    let run_dir_str = run_dir.display().to_string();
    run_tmux_checked(
        run_id,
        &[
            "new-session",
            "-d",
            "-s",
            &session,
            "-n",
            "broker",
            "-c",
            &run_dir_str,
            "-x",
            "160",
            "-y",
            "48",
            &cat_bin,
        ],
    )?;
    run_tmux_checked(run_id, &["set-option", "-g", "remain-on-exit", "on"])?;
    run_tmux_checked(run_id, &["set-option", "-g", "allow-rename", "off"])?;
    run_tmux_checked(
        run_id,
        &["set-option", "-g", "-w", "automatic-rename", "off"],
    )?;
    Ok(())
}

pub(crate) fn ensure_pane(
    run_id: &str,
    role: &str,
    work_dir: &Path,
    command: &[String],
) -> Result<(), DriverError> {
    let session = session_name(run_id);
    let expected_title = pane_title(run_id, role);
    let work_dir_str = work_dir.display().to_string();

    let obs = observe(run_id);
    if let Some(existing) = obs.panes.iter().find(|p| p.window_name == role) {
        if existing.title == expected_title && existing.alive {
            return Ok(());
        }
        let mut args: Vec<String> = vec![
            "respawn-pane".to_owned(),
            "-k".to_owned(),
            "-t".to_owned(),
            existing.pane_id.clone(),
            "-c".to_owned(),
            work_dir_str,
        ];
        args.extend(command.iter().cloned());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_tmux_checked(run_id, &refs)?;
        run_tmux_checked(
            run_id,
            &[
                "select-pane",
                "-t",
                &existing.pane_id,
                "-T",
                &expected_title,
            ],
        )?;
        return Ok(());
    }

    let target = format!("={session}");
    let mut args: Vec<String> = vec![
        "new-window".to_owned(),
        "-d".to_owned(),
        "-P".to_owned(),
        "-F".to_owned(),
        "#{pane_id}".to_owned(),
        "-t".to_owned(),
        target,
        "-n".to_owned(),
        role.to_owned(),
        "-c".to_owned(),
        work_dir_str,
    ];
    args.extend(command.iter().cloned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let new_pane_id = run_tmux_checked(run_id, &refs)?.trim().to_owned();
    run_tmux_checked(
        run_id,
        &["select-pane", "-t", &new_pane_id, "-T", &expected_title],
    )?;
    Ok(())
}

fn pane_id_for_role(run_id: &str, role: &str) -> Result<String, DriverError> {
    let target = format!("={}", session_name(run_id));
    if let Ok(out) = run_tmux(
        run_id,
        &[
            "list-panes",
            "-s",
            "-t",
            &target,
            "-F",
            "#{pane_id}|@@|#{window_name}",
        ],
    ) && out.status.success()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            if let Some((pane_id, window_name)) = line.split_once("|@@|")
                && window_name == role
            {
                return Ok(pane_id.to_owned());
            }
        }
    }
    Err(DriverError::Runtime(format!(
        "tmux pane for role {role} not found"
    )))
}

pub(crate) async fn send_line(
    run_id: &str,
    role: &str,
    text: &str,
    enter_delay: Duration,
) -> Result<(), DriverError> {
    let pane_id = pane_id_for_role(run_id, role)?;
    if !text.is_empty() {
        run_tmux_checked(run_id, &["send-keys", "-t", &pane_id, "-l", "--", text])?;
        if !enter_delay.is_zero() {
            tokio::time::sleep(enter_delay).await;
        }
    }
    run_tmux_checked(run_id, &["send-keys", "-t", &pane_id, "Enter"])?;
    Ok(())
}

pub(crate) fn send_key(run_id: &str, role: &str, key: &str) -> Result<(), DriverError> {
    let pane_id = pane_id_for_role(run_id, role)?;
    let tmux_key = match key {
        "enter" | "Enter" => "Enter",
        "down" | "Down" => "Down",
        "up" | "Up" => "Up",
        "escape" | "Escape" => "Escape",
        other => other,
    };
    run_tmux_checked(run_id, &["send-keys", "-t", &pane_id, tmux_key])?;
    Ok(())
}

pub(crate) fn capture_screen(run_id: &str, role: &str) -> Result<String, DriverError> {
    let pane_id = pane_id_for_role(run_id, role)?;
    run_tmux_checked(
        run_id,
        &["capture-pane", "-p", "-J", "-S", "-500", "-t", &pane_id],
    )
}

pub(crate) async fn teardown_run(run_id: &str) -> Result<(), DriverError> {
    let socket = socket_name(run_id);
    let expected = format!("agentelegraph-e2e-{run_id}");
    if socket != expected {
        return Err(DriverError::Runtime(format!(
            "refusing to kill unexpected tmux socket {socket}"
        )));
    }

    if find_on_path("tmux").is_some()
        && let Ok(out) = run_tmux(run_id, &["list-sessions"])
        && out.status.success()
    {
        let _ = run_tmux(run_id, &["kill-server"]);
        for _ in 0..20 {
            let still_up = run_tmux(run_id, &["list-sessions"]).is_ok_and(|o| o.status.success());
            if !still_up {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    let server_up = find_on_path("tmux").is_some()
        && run_tmux(run_id, &["list-sessions"]).is_ok_and(|o| o.status.success());
    if !server_up {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            let uid = rustix::process::getuid().as_raw();
            let tmux_tmp_dir = std::env::var("TMUX_TMPDIR").unwrap_or_else(|_| "/tmp".to_owned());
            let socket_path = std::path::PathBuf::from(tmux_tmp_dir.trim_end_matches('/'))
                .join(format!("tmux-{uid}"))
                .join(&socket);
            if let Ok(meta) = socket_path.symlink_metadata()
                && meta.file_type().is_socket()
            {
                let _ = std::fs::remove_file(&socket_path);
            }
        }
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parse_tmux_windows_and_panes_matches_jq_behavior() {
        let windows = parse_tmux_windows("@0|@@|broker|@@|1\n@1|@@|peer-alpha|@@|1\n");
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].id, "@0");
        assert_eq!(windows[0].name, "broker");
        assert_eq!(windows[0].pane_count, 1);

        let panes = parse_tmux_panes(
            "%0|@@|broker|@@|1234|@@|0|@@||@@|agentelegraph-e2e-demo:broker\n\
             %1|@@|peer-alpha|@@|5678|@@|1|@@|137|@@|agentelegraph-e2e-demo:peer-alpha\n",
            "agentelegraph-e2e-demo:",
        );
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].role, "broker");
        assert!(panes[0].alive);
        assert_eq!(panes[0].pid, Some(1234));
        assert_eq!(panes[0].dead_status, None);

        assert_eq!(panes[1].role, "peer-alpha");
        assert!(!panes[1].alive);
        assert_eq!(panes[1].dead_status, Some(137));
    }
}
