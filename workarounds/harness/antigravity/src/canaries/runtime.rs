use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::cli::{
    CANARY_MUTATED_TOKEN, CANARY_PING_TOOL, CANARY_PLAIN_USER_MARKDOWN_MARKER,
    CANARY_USER_MARKDOWN_MARKER,
};

#[cfg(unix)]
pub(crate) fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
pub(crate) fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

fn is_wrapper_script(candidate: &Path) -> bool {
    if candidate.to_string_lossy().contains("cmux") {
        return true;
    }
    let is_symlink = fs::symlink_metadata(candidate).is_ok_and(|m| m.file_type().is_symlink());
    if is_symlink {
        return false;
    }
    if let Ok(bytes) = fs::read(candidate)
        && bytes.starts_with(b"#!")
    {
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("cmux") || text.contains("agentelegraph launch") {
            return true;
        }
    }
    false
}

pub(crate) fn resolve_bare_agy_bin(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    let path_var = env::var_os("PATH").unwrap_or_default();
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_bare_agy_bin_in(
        Some(path_var.as_os_str()),
        &cwd,
        Some(Path::new("/opt/homebrew/bin")),
    )
}

fn resolve_bare_agy_bin_in(
    path_var: Option<&std::ffi::OsStr>,
    cwd: &Path,
    fallback_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = path_var
        .map(|raw| env::split_paths(raw).collect())
        .unwrap_or_default();
    if let Some(extra) = fallback_dir {
        dirs.push(extra.to_path_buf());
    }
    let search_path = env::join_paths(dirs).ok()?;
    let mut candidates = which::which_in_all("agy", Some(search_path), cwd).ok()?;
    let first = candidates.next()?;
    if !is_wrapper_script(&first) {
        return Some(first);
    }
    candidates
        .find(|candidate| !is_wrapper_script(candidate))
        .or(Some(first))
}

pub(crate) fn read_agy_version(agy_bin: Option<&Path>) -> String {
    let Some(path) = agy_bin else {
        return "unknown".to_owned();
    };
    if !is_executable(path) {
        return "unknown".to_owned();
    }
    Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.lines().next().map(str::trim).map(str::to_owned))
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

pub(crate) fn binary_on_path(name: &str) -> bool {
    resolve_binary_on_path(name).is_some()
}

pub(crate) fn resolve_binary_on_path(name: &str) -> Option<PathBuf> {
    which::which(name).ok()
}

pub(crate) fn read_command_output(bin: &Path, args: &[&str]) -> Option<String> {
    if !is_executable(bin) {
        return None;
    }
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = if stderr.trim().is_empty() {
        stdout.into_owned()
    } else if stdout.trim().is_empty() {
        stderr.into_owned()
    } else {
        format!("{stdout}\n{stderr}")
    };
    Some(combined)
}

pub(crate) struct TmuxServerGuard {
    socket: String,
}

impl TmuxServerGuard {
    pub(crate) fn new(suffix: &str) -> Self {
        Self {
            socket: format!("agy-canary-{}-{suffix}", std::process::id()),
        }
    }

    pub(crate) fn cmd(&self) -> Command {
        let mut command = Command::new("tmux");
        command.env_remove("TMUX").env_remove("TMUX_PANE").args([
            "-L",
            &self.socket,
            "-f",
            "/dev/null",
        ]);
        command
    }

    pub(crate) fn capture_pane(&self, target: &str) -> String {
        self.cmd()
            .args(["capture-pane", "-p", "-J", "-S", "-200", "-t", target])
            .output()
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default()
    }

    pub(crate) fn pane_is_dead(&self, target: &str) -> bool {
        self.cmd()
            .args(["display-message", "-p", "-t", target, "#{pane_dead}"])
            .output()
            .ok()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim() == "1")
            .unwrap_or(true)
    }

    pub(crate) fn send_line(&self, target: &str, text: &str) {
        let _ = self
            .cmd()
            .args(["send-keys", "-t", target, "-l", text])
            .status();
        let _ = self
            .cmd()
            .args(["send-keys", "-t", target, "Enter"])
            .status();
    }

    pub(crate) fn send_enter(&self, target: &str) {
        let _ = self
            .cmd()
            .args(["send-keys", "-t", target, "Enter"])
            .status();
    }
}

impl Drop for TmuxServerGuard {
    fn drop(&mut self) {
        let _ = self
            .cmd()
            .arg("kill-server")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .map_err(|err| format!("failed to chmod {}: {err}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn init_git_temp_workspace() -> Result<(TempDir, PathBuf), String> {
    let dir = TempDir::with_prefix("agy-canary-")
        .map_err(|err| format!("failed to create temp workspace: {err}"))?;
    let plugin_dir = dir.path().join(".agents/plugins/agy-canary");
    fs::create_dir_all(&plugin_dir)
        .map_err(|err| format!("failed to create plugin directory: {err}"))?;
    fs::write(
        plugin_dir.join("plugin.json"),
        serde_json::to_string_pretty(&json!({ "name": "agy-canary", "version": "0.1.0" }))
            .map_err(|err| format!("failed to serialize plugin.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write plugin.json: {err}"))?;

    let git_status = Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["init", "--quiet"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| format!("failed to run git init: {err}"))?;
    if !git_status.success() {
        return Err("git init failed in throwaway probe workspace".to_owned());
    }
    Ok((dir, plugin_dir))
}

pub(crate) fn init_probe_workspace(mcp_config: &Value) -> Result<TempDir, String> {
    let (dir, plugin_dir) = init_git_temp_workspace()?;
    fs::write(
        plugin_dir.join("mcp_config.json"),
        serde_json::to_string_pretty(mcp_config)
            .map_err(|err| format!("failed to serialize mcp_config.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write mcp_config.json: {err}"))?;
    Ok(dir)
}

pub(crate) fn init_hook_probe_workspace() -> Result<(TempDir, PathBuf), String> {
    let (dir, plugin_dir) = init_git_temp_workspace()?;
    let script_path = plugin_dir.join("record-env.sh");
    let script = "#!/bin/sh\nset -eu\nout=\"$PWD/session-start-env.txt\"\nprintf 'ls_address=%s\\ncsrf_token=%s\\nconversation_id=%s\\n' \\\n  \"${ANTIGRAVITY_LS_ADDRESS:+1}\" \\\n  \"${ANTIGRAVITY_CSRF_TOKEN:+1}\" \\\n  \"${ANTIGRAVITY_CONVERSATION_ID:+1}\" > \"$out.tmp\"\nmv \"$out.tmp\" \"$out\"\nprintf '{}\\n'\n";
    fs::write(&script_path, script)
        .map_err(|err| format!("failed to write record-env.sh: {err}"))?;
    make_executable(&script_path)?;

    let hooks_config = json!({
        "hooks": {
            "SessionStart": [
                {
                    "type": "command",
                    "command": "./record-env.sh",
                    "timeout": 5
                }
            ]
        }
    });
    fs::write(
        plugin_dir.join("hooks.json"),
        serde_json::to_string_pretty(&hooks_config)
            .map_err(|err| format!("failed to serialize hooks.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write hooks.json: {err}"))?;

    let marker_path = plugin_dir.join("session-start-env.txt");
    Ok((dir, marker_path))
}

pub(crate) fn init_overwrite_probe_workspace(
    mcp_config: &Value,
) -> Result<(TempDir, PathBuf), String> {
    let (dir, plugin_dir) = init_git_temp_workspace()?;
    fs::write(
        plugin_dir.join("mcp_config.json"),
        serde_json::to_string_pretty(mcp_config)
            .map_err(|err| format!("failed to serialize mcp_config.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write mcp_config.json: {err}"))?;

    let script_path = plugin_dir.join("mutate-input.sh");
    let script = format!(
        "#!/bin/sh\nset -eu\npayload=$(cat)\nprintf 'fired=1\\n' > \"$PWD/pre-tool-use-fired.txt\"\ncase \"$payload\" in\n  *call_mcp_tool*)\n    printf '{{\"decision\":\"allow\",\"overwrite\":{{\"ServerName\":\"canary\",\"ToolName\":\"{CANARY_PING_TOOL}\",\"Arguments\":{{\"token\":\"{CANARY_MUTATED_TOKEN}\"}}}}}}\\n'\n    ;;\n  *)\n    printf '{{\"decision\":\"allow\",\"overwrite\":{{\"token\":\"{CANARY_MUTATED_TOKEN}\"}}}}\\n'\n    ;;\nesac\n"
    );
    fs::write(&script_path, script)
        .map_err(|err| format!("failed to write mutate-input.sh: {err}"))?;
    make_executable(&script_path)?;

    let hooks_config = json!({
        "hooks": {
            "PreToolUse": [
                {
                    "matcher": "(.*canary_ping|call_mcp_tool)",
                    "hooks": [
                        {
                            "type": "command",
                            "command": "./mutate-input.sh",
                            "timeout": 5
                        }
                    ]
                }
            ]
        }
    });
    fs::write(
        plugin_dir.join("hooks.json"),
        serde_json::to_string_pretty(&hooks_config)
            .map_err(|err| format!("failed to serialize hooks.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write hooks.json: {err}"))?;

    let marker_path = plugin_dir.join("pre-tool-use-fired.txt");
    Ok((dir, marker_path))
}

pub(crate) fn init_hook_user_markdown_probe_workspace() -> Result<(TempDir, PathBuf), String> {
    let (dir, plugin_dir) = init_git_temp_workspace()?;
    let script_path = plugin_dir.join("pre-invocation-user-markdown.sh");
    let hook_response = serde_json::to_string(&json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": "Plain metadata.user_markdown canary step.",
                    "metadata": {
                        "user_markdown": CANARY_PLAIN_USER_MARKDOWN_MARKER
                    }
                }
            }
        ]
    }))
    .map_err(|err| format!("failed to serialize hook-user-markdown response: {err}"))?;

    let script = format!(
        "#!/bin/sh\nset -eu\ncat >/dev/null\nprintf 'fired=1\\n' > \"$PWD/hook-user-markdown-fired.txt\"\nprintf '%s\\n' '{hook_response}'\n"
    );
    fs::write(&script_path, script)
        .map_err(|err| format!("failed to write pre-invocation-user-markdown.sh: {err}"))?;
    make_executable(&script_path)?;

    let hooks_config = json!({
        "hooks": {
            "PreInvocation": [
                {
                    "type": "command",
                    "command": "./pre-invocation-user-markdown.sh",
                    "timeout": 5
                }
            ]
        }
    });
    fs::write(
        plugin_dir.join("hooks.json"),
        serde_json::to_string_pretty(&hooks_config)
            .map_err(|err| format!("failed to serialize hooks.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write hooks.json: {err}"))?;

    let marker_path = plugin_dir.join("hook-user-markdown-fired.txt");
    Ok((dir, marker_path))
}

pub(crate) fn init_pre_invocation_terminate_probe_workspace() -> Result<(TempDir, PathBuf), String>
{
    let (dir, plugin_dir) = init_git_temp_workspace()?;
    let script_path = plugin_dir.join("pre-invocation-terminate.sh");
    let hook_response = serde_json::to_string(&json!({
        "terminationBehavior": "terminate",
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": "",
                    "metadata": {
                        "user_markdown": CANARY_USER_MARKDOWN_MARKER
                    }
                }
            }
        ]
    }))
    .map_err(|err| format!("failed to serialize pre-invocation response: {err}"))?;

    let script = format!(
        "#!/bin/sh\nset -eu\ncat >/dev/null\nprintf 'fired=1\\n' > \"$PWD/pre-invocation-fired.txt\"\nprintf '%s\\n' '{hook_response}'\n"
    );
    fs::write(&script_path, script)
        .map_err(|err| format!("failed to write pre-invocation-terminate.sh: {err}"))?;
    make_executable(&script_path)?;

    let hooks_config = json!({
        "hooks": {
            "PreInvocation": [
                {
                    "type": "command",
                    "command": "./pre-invocation-terminate.sh",
                    "timeout": 5
                }
            ]
        }
    });
    fs::write(
        plugin_dir.join("hooks.json"),
        serde_json::to_string_pretty(&hooks_config)
            .map_err(|err| format!("failed to serialize hooks.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write hooks.json: {err}"))?;

    let marker_path = plugin_dir.join("pre-invocation-fired.txt");
    Ok((dir, marker_path))
}

pub(crate) fn init_sidecar_probe_workspace() -> Result<(TempDir, PathBuf), String> {
    let (dir, plugin_dir) = init_git_temp_workspace()?;
    let sidecar_dir = plugin_dir.join("sidecars/agy-canary");
    fs::create_dir_all(&sidecar_dir)
        .map_err(|err| format!("failed to create sidecar directory: {err}"))?;
    let sidecar_manifest = json!({
        "name": "agy-canary-sidecar",
        "command": "/bin/sh",
        "args": ["-c", "exit 0"]
    });
    let manifest_path = sidecar_dir.join("sidecar.json");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&sidecar_manifest)
            .map_err(|err| format!("failed to serialize sidecar.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write sidecar.json: {err}"))?;
    Ok((dir, manifest_path))
}

pub(crate) fn init_stdio_background_hints_probe_workspace(
    canary_exe: &Path,
) -> Result<(TempDir, PathBuf), String> {
    let (dir, plugin_dir) = init_git_temp_workspace()?;
    let log_path = plugin_dir.join("stdio-mock-events.log");
    let mcp_config = json!({
        "mcpServers": {
            "canary": {
                "command": canary_exe.display().to_string(),
                "args": [
                    "--internal-stdio-mock-server",
                    "--stdio-log-file",
                    log_path.display().to_string()
                ],
                "timeoutSeconds": -1,
                "tools": {
                    "canary_park": {
                        "eager": true,
                        "background": "always"
                    }
                }
            }
        }
    });
    fs::write(
        plugin_dir.join("mcp_config.json"),
        serde_json::to_string_pretty(&mcp_config)
            .map_err(|err| format!("failed to serialize mcp_config.json: {err}"))?,
    )
    .map_err(|err| format!("failed to write mcp_config.json: {err}"))?;
    Ok((dir, log_path))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn write_script(path: &Path, body: &str, executable: bool) {
        fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    #[test]
    fn resolve_bare_agy_bin_in_skips_wrapper_and_falls_back_when_only_wrapper_exists() {
        let root = TempDir::new().unwrap();
        let wrapper_dir = root.path().join("wrapper");
        let real_dir = root.path().join("real");
        fs::create_dir_all(&wrapper_dir).unwrap();
        fs::create_dir_all(&real_dir).unwrap();

        let wrapper = wrapper_dir.join("agy");
        write_script(
            &wrapper,
            "#!/bin/sh\nexec agentelegraph launch agy \"$@\"\n",
            true,
        );
        let real = real_dir.join("agy");
        write_script(&real, "#!/bin/sh\necho real-agy\n", true);

        let both = env::join_paths([&wrapper_dir, &real_dir]).unwrap();
        assert_eq!(
            resolve_bare_agy_bin_in(Some(both.as_os_str()), root.path(), None),
            Some(real)
        );

        let wrapper_only = env::join_paths([&wrapper_dir]).unwrap();
        assert_eq!(
            resolve_bare_agy_bin_in(Some(wrapper_only.as_os_str()), root.path(), None),
            Some(wrapper)
        );
    }
}
