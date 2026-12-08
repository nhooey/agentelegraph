use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cli::{DriverError, Scenario};
use crate::state::{
    MuxObservedState, MuxPane, MuxWindow, find_on_path, pid_is_alive, read_pid_file,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CmuxStateFile {
    #[serde(default)]
    workspace_id: String,
    #[serde(default)]
    initial_surface_ref: String,
    #[serde(default)]
    roles: BTreeMap<String, String>,
}

pub(crate) fn ws_title(run_id: &str) -> String {
    format!("agentelegraph-e2e ({run_id})")
}

pub(crate) fn ws_desc(run_id: &str, scenario: Scenario) -> String {
    format!(
        "agentelegraph-e2e run={run_id} scenario={}",
        scenario.as_str()
    )
}

pub(crate) fn pane_prefix(run_id: &str) -> String {
    format!("agentelegraph-e2e ({run_id}): ")
}

pub(crate) fn pane_title(run_id: &str, role: &str) -> String {
    format!("agentelegraph-e2e ({run_id}): {role}")
}

fn state_file_path(run_dir: &Path) -> PathBuf {
    run_dir.join("cmux-state.json")
}

fn read_state_file(run_dir: &Path) -> CmuxStateFile {
    std::fs::read_to_string(state_file_path(run_dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<CmuxStateFile>(&raw).ok())
        .unwrap_or_default()
}

fn write_state_file(run_dir: &Path, state: &CmuxStateFile) -> Result<(), DriverError> {
    let path = state_file_path(run_dir);
    let tmp = run_dir.join("cmux-state.json.tmp");
    let serialized = serde_json::to_string_pretty(state)
        .map_err(|err| DriverError::Runtime(format!("serialize cmux-state.json: {err}")))?;
    std::fs::write(&tmp, format!("{serialized}\n"))
        .map_err(|err| DriverError::Runtime(format!("write {}: {err}", tmp.display())))?;
    std::fs::rename(&tmp, &path)
        .map_err(|err| DriverError::Runtime(format!("rename {}: {err}", path.display())))?;
    Ok(())
}

fn run_cmux(args: &[&str]) -> Result<Output, DriverError> {
    Command::new("cmux")
        .args(args)
        .output()
        .map_err(|err| DriverError::Runtime(format!("failed to execute cmux: {err}")))
}

fn run_cmux_checked(args: &[&str]) -> Result<String, DriverError> {
    let output = run_cmux(args)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(DriverError::Runtime(format!(
            "cmux {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn require_bin() -> Result<(), DriverError> {
    if find_on_path("cmux").is_none() {
        return Err(DriverError::Runtime(
            "cmux executable not found on PATH".to_owned(),
        ));
    }
    Ok(())
}

pub(crate) fn shell_quote_one(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

pub(crate) fn shell_quote_cmd(args: &[String]) -> String {
    args.iter()
        .map(|a| shell_quote_one(a))
        .collect::<Vec<_>>()
        .join(" ")
}

fn read_cmux_pids(run_dir: &Path) -> (BTreeMap<String, u32>, BTreeMap<String, bool>) {
    let mut pids = BTreeMap::new();
    let mut alive = BTreeMap::new();
    let pids_dir = run_dir.join("pids");
    let Ok(entries) = std::fs::read_dir(&pids_dir) else {
        return (pids, alive);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("pid") {
            continue;
        }
        let Some(role) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(pid) = read_pid_file(&path) {
            pids.insert(role.to_owned(), pid);
            alive.insert(role.to_owned(), pid_is_alive(pid));
        }
    }
    (pids, alive)
}

fn workspace_matches_run(ws: &Value, recorded_ws_id: &str, title: &str, run_id: &str) -> bool {
    let id = ws.get("id").and_then(Value::as_str).unwrap_or("");
    if !recorded_ws_id.is_empty() && id == recorded_ws_id {
        return true;
    }
    let ws_t = ws.get("title").and_then(Value::as_str).unwrap_or("");
    let ws_d = ws.get("description").and_then(Value::as_str).unwrap_or("");
    ws_t == title && ws_d.starts_with(&format!("agentelegraph-e2e run={run_id} "))
}

pub(crate) fn parse_cmux_observe(
    tree: &Value,
    run_id: &str,
    recorded_ws_id: &str,
    server_alive: bool,
    pids: &BTreeMap<String, u32>,
    alive_map: &BTreeMap<String, bool>,
) -> MuxObservedState {
    let title = ws_title(run_id);
    let prefix = pane_prefix(run_id);

    let matched_workspaces: Vec<&Value> = if server_alive {
        tree.get("windows")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(|w| {
                w.get("workspaces")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
            })
            .filter(|ws| workspace_matches_run(ws, recorded_ws_id, &title, run_id))
            .collect()
    } else {
        Vec::new()
    };

    let windows: Vec<MuxWindow> = matched_workspaces
        .iter()
        .map(|ws| MuxWindow {
            id: ws
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            name: ws
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            pane_count: ws
                .get("panes")
                .and_then(Value::as_array)
                .map_or(0, |arr| arr.len() as u64),
        })
        .collect();

    let mut panes = Vec::new();
    for ws in &matched_workspaces {
        for pane in ws
            .get("panes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for surf in pane
                .get("surfaces")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let surf_title = surf.get("title").and_then(Value::as_str).unwrap_or("");
                let Some(role) = surf_title.strip_prefix(&prefix) else {
                    continue;
                };
                let pid = pids.get(role).copied();
                let is_alive = match pid {
                    None => true,
                    Some(_) => alive_map.get(role).copied().unwrap_or(false),
                };
                panes.push(MuxPane {
                    pane_id: surf
                        .get("ref")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    window_name: role.to_owned(),
                    title: surf_title.to_owned(),
                    role: role.to_owned(),
                    pid,
                    alive: is_alive,
                    dead_status: None,
                });
            }
        }
    }

    let target = matched_workspaces
        .first()
        .and_then(|ws| ws.get("id"))
        .and_then(Value::as_str)
        .map_or_else(|| title.clone(), str::to_owned);

    MuxObservedState {
        backend: "cmux".to_owned(),
        target,
        server_alive,
        session_name: title,
        session_exists: !matched_workspaces.is_empty(),
        windows,
        panes,
    }
}

pub(crate) fn find_matching_workspace_ids(
    tree: &Value,
    run_id: &str,
    recorded_ws_id: &str,
) -> Vec<String> {
    let title = ws_title(run_id);
    tree.get("windows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|w| {
            w.get("workspaces")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .filter(|ws| workspace_matches_run(ws, recorded_ws_id, &title, run_id))
        .filter_map(|ws| ws.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

pub(crate) fn observe(run_id: &str, run_dir: &Path) -> MuxObservedState {
    let state = read_state_file(run_dir);
    let mut server_alive = false;
    let mut tree = serde_json::json!({ "windows": [] });

    if find_on_path("cmux").is_some()
        && let Ok(ping_out) = run_cmux(&["ping"])
        && ping_out.status.success()
    {
        server_alive = true;
        if let Ok(tree_out) = run_cmux(&["tree", "--all", "--json"])
            && tree_out.status.success()
            && let Ok(parsed) = serde_json::from_slice::<Value>(&tree_out.stdout)
        {
            tree = parsed;
        }
    }

    let (pids, alive_map) = read_cmux_pids(run_dir);
    parse_cmux_observe(
        &tree,
        run_id,
        &state.workspace_id,
        server_alive,
        &pids,
        &alive_map,
    )
}

pub(crate) async fn ensure_session(
    run_id: &str,
    scenario: Scenario,
    run_dir: &Path,
) -> Result<(), DriverError> {
    require_bin()?;
    let ping = run_cmux(&["ping"])?;
    if !ping.status.success() {
        return Err(DriverError::Runtime(
            "cmux server is not reachable (cmux ping failed)".to_owned(),
        ));
    }

    let obs = observe(run_id, run_dir);
    if obs.session_exists {
        return Ok(());
    }

    let title = ws_title(run_id);
    let desc = ws_desc(run_id, scenario);
    let run_dir_str = run_dir.display().to_string();
    let cat_bin = find_on_path("cat")
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "/bin/cat".to_owned());

    run_cmux_checked(&[
        "--id-format",
        "uuids",
        "new-workspace",
        "--name",
        &title,
        "--description",
        &desc,
        "--cwd",
        &run_dir_str,
        "--command",
        &cat_bin,
        "--focus",
        "false",
    ])?;

    for _ in 0..20 {
        let tree_raw = run_cmux_checked(&["tree", "--all", "--json"])?;
        if let Ok(tree) = serde_json::from_str::<Value>(&tree_raw) {
            let found_ws = tree
                .get("windows")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|w| {
                    w.get("workspaces")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .find(|ws| {
                    ws.get("title").and_then(Value::as_str) == Some(title.as_str())
                        && ws.get("description").and_then(Value::as_str) == Some(desc.as_str())
                });
            if let Some(ws) = found_ws
                && let Some(ws_id) = ws.get("id").and_then(Value::as_str)
            {
                let init_surf = ws
                    .get("panes")
                    .and_then(Value::as_array)
                    .and_then(|p| p.first())
                    .and_then(|p| p.get("surfaces"))
                    .and_then(Value::as_array)
                    .and_then(|s| s.first())
                    .and_then(|s| s.get("ref"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let state = CmuxStateFile {
                    workspace_id: ws_id.to_owned(),
                    initial_surface_ref: init_surf,
                    roles: BTreeMap::new(),
                };
                write_state_file(run_dir, &state)?;
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    Err(DriverError::Timeout(format!(
        "timed out waiting for newly created cmux workspace {title}"
    )))
}

pub(crate) async fn ensure_pane(
    run_id: &str,
    run_dir: &Path,
    role: &str,
    work_dir: &Path,
    command: &[String],
) -> Result<(), DriverError> {
    if work_dir.as_os_str().is_empty() {
        return Err(DriverError::Runtime(
            "work_dir is required for mux_ensure_pane".to_owned(),
        ));
    }

    let expected_title = pane_title(run_id, role);
    let obs = observe(run_id, run_dir);
    let mut state = read_state_file(run_dir);
    if state.workspace_id.is_empty() {
        return Err(DriverError::Runtime(format!(
            "cmux workspace_id missing in {}",
            state_file_path(run_dir).display()
        )));
    }
    let ws_id = state.workspace_id.clone();
    let shell_cmd = shell_quote_cmd(command);

    if let Some(existing) = obs.panes.iter().find(|p| p.role == role) {
        if existing.alive {
            return Ok(());
        }
        run_cmux_checked(&[
            "rename-tab",
            "--workspace",
            &ws_id,
            "--surface",
            &existing.pane_id,
            "--title",
            &expected_title,
        ])?;
        run_cmux_checked(&[
            "respawn-pane",
            "--workspace",
            &ws_id,
            "--surface",
            &existing.pane_id,
            "--command",
            &shell_cmd,
        ])?;
        state
            .roles
            .insert(role.to_owned(), existing.pane_id.clone());
        write_state_file(run_dir, &state)?;
        return Ok(());
    }

    if !state.initial_surface_ref.is_empty() {
        let init_surf = state.initial_surface_ref.clone();
        run_cmux_checked(&[
            "rename-tab",
            "--workspace",
            &ws_id,
            "--surface",
            &init_surf,
            "--title",
            &expected_title,
        ])?;
        run_cmux_checked(&[
            "respawn-pane",
            "--workspace",
            &ws_id,
            "--surface",
            &init_surf,
            "--command",
            &shell_cmd,
        ])?;
        state.initial_surface_ref.clear();
        state.roles.insert(role.to_owned(), init_surf);
        write_state_file(run_dir, &state)?;
        return Ok(());
    }

    let known_surfs: BTreeSet<String> = state.roles.values().cloned().collect();
    run_cmux_checked(&[
        "new-pane",
        "--type",
        "terminal",
        "--direction",
        "right",
        "--workspace",
        &ws_id,
        "--focus",
        "false",
        "--command",
        &shell_cmd,
    ])?;

    for _ in 0..20 {
        let tree_raw = run_cmux_checked(&["tree", "--all", "--json"])?;
        if let Ok(tree) = serde_json::from_str::<Value>(&tree_raw) {
            let new_surf = tree
                .get("windows")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|w| {
                    w.get("workspaces")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .filter(|ws| ws.get("id").and_then(Value::as_str) == Some(ws_id.as_str()))
                .flat_map(|ws| {
                    ws.get("panes")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .flat_map(|p| {
                    p.get("surfaces")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .filter_map(|s| s.get("ref").and_then(Value::as_str))
                .find(|r| !known_surfs.contains(*r))
                .map(str::to_owned);

            if let Some(surf_ref) = new_surf {
                run_cmux_checked(&[
                    "rename-tab",
                    "--workspace",
                    &ws_id,
                    "--surface",
                    &surf_ref,
                    "--title",
                    &expected_title,
                ])?;
                state.roles.insert(role.to_owned(), surf_ref);
                write_state_file(run_dir, &state)?;
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    Err(DriverError::Timeout(format!(
        "timed out discovering newly created cmux surface for role {role} in workspace {ws_id}"
    )))
}

fn target_for_role(
    run_id: &str,
    run_dir: &Path,
    role: &str,
) -> Result<(String, String), DriverError> {
    let obs = observe(run_id, run_dir);
    let surf_ref = obs
        .panes
        .iter()
        .find(|p| p.role == role)
        .map(|p| p.pane_id.clone());
    match (obs.target.is_empty(), surf_ref) {
        (false, Some(surf)) if !surf.is_empty() => Ok((obs.target, surf)),
        _ => Err(DriverError::Runtime(format!(
            "cmux surface for role {role} not found"
        ))),
    }
}

pub(crate) fn send_line(
    run_id: &str,
    run_dir: &Path,
    role: &str,
    text: &str,
) -> Result<(), DriverError> {
    let (ws_id, surf_ref) = target_for_role(run_id, run_dir, role)?;
    if !text.is_empty() {
        run_cmux_checked(&[
            "send",
            "--workspace",
            &ws_id,
            "--surface",
            &surf_ref,
            "--paste",
            "--",
            text,
        ])?;
    }
    run_cmux_checked(&[
        "send-key",
        "--workspace",
        &ws_id,
        "--surface",
        &surf_ref,
        "enter",
    ])?;
    Ok(())
}

pub(crate) fn send_key(
    run_id: &str,
    run_dir: &Path,
    role: &str,
    key: &str,
) -> Result<(), DriverError> {
    let (ws_id, surf_ref) = target_for_role(run_id, run_dir, role)?;
    let cmux_key = match key {
        "Enter" | "enter" => "enter",
        "Down" | "down" => "down",
        "Up" | "up" => "up",
        "Escape" | "escape" => "escape",
        other => other,
    };
    run_cmux_checked(&[
        "send-key",
        "--workspace",
        &ws_id,
        "--surface",
        &surf_ref,
        cmux_key,
    ])?;
    Ok(())
}

pub(crate) fn capture_screen(
    run_id: &str,
    run_dir: &Path,
    role: &str,
) -> Result<String, DriverError> {
    let (ws_id, surf_ref) = target_for_role(run_id, run_dir, role)?;
    run_cmux_checked(&[
        "read-screen",
        "--workspace",
        &ws_id,
        "--surface",
        &surf_ref,
        "--scrollback",
        "--lines",
        "500",
    ])
}

pub(crate) fn teardown_run(run_id: &str, run_dir: &Path) -> Result<(), DriverError> {
    let state = read_state_file(run_dir);
    if find_on_path("cmux").is_none() {
        return Ok(());
    }
    let Ok(ping) = run_cmux(&["ping"]) else {
        return Ok(());
    };
    if !ping.status.success() {
        return Ok(());
    }
    let tree = run_cmux(&["tree", "--all", "--json"])
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
        .unwrap_or_else(|| serde_json::json!({ "windows": [] }));

    for ws_id in find_matching_workspace_ids(&tree, run_id, &state.workspace_id) {
        let _ = run_cmux(&["close-workspace", "--workspace", &ws_id]);
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn parse_cmux_observe_scopes_strictly_to_run_workspace() {
        let tree = serde_json::json!({
            "windows": [{
                "workspaces": [
                    {
                        "id": "USER-PREEXISTING-WS",
                        "title": "User Main Session",
                        "description": null,
                        "panes": [{
                            "ref": "pane:1",
                            "surfaces": [{
                                "ref": "surface:1",
                                "title": "editor"
                            }]
                        }]
                    },
                    {
                        "id": "RUN-WS-2",
                        "title": "agentelegraph-e2e (cmux-01)",
                        "description": "agentelegraph-e2e run=cmux-01 scenario=live",
                        "panes": [{
                            "ref": "pane:20",
                            "surfaces": [{
                                "ref": "surface:200",
                                "title": "agentelegraph-e2e (cmux-01): broker"
                            }]
                        }]
                    }
                ]
            }]
        });

        let mut pids = BTreeMap::new();
        pids.insert("broker".to_owned(), 4242);
        let mut alive = BTreeMap::new();
        alive.insert("broker".to_owned(), false);

        let obs = parse_cmux_observe(&tree, "cmux-01", "", true, &pids, &alive);
        assert!(obs.session_exists);
        assert_eq!(obs.target, "RUN-WS-2");
        assert_eq!(obs.windows.len(), 1);
        assert_eq!(obs.panes.len(), 1);
        assert_eq!(obs.panes[0].role, "broker");
        assert_eq!(obs.panes[0].pid, Some(4242));
        assert!(!obs.panes[0].alive);

        let teardown_ids = find_matching_workspace_ids(&tree, "cmux-01", "");
        assert_eq!(teardown_ids, vec!["RUN-WS-2"]);
    }
}
