//! Per-peer workspace and plugin configuration staging driven by [`HarnessAdapter`].

use std::path::{Path, PathBuf};
use std::process::Command;

use agentelegraph::core::{EmbeddedAsset, MuxE2eStagedAssetKind, SHARED_SKILL_MD};
use agentelegraph::util::format_shell_command;
use serde_json::{Value, json};

use crate::cli::{DriverError, PeerHarness, RunConfig, Scenario, TransportArg};
use crate::state::{DesiredPeerSpec, read_broker_port, to_pretty_json};

use super::create_private_dir;

fn read_asset(asset: EmbeddedAsset) -> String {
    if let Ok(override_dir) = std::env::var("AGENTELEGRAPH_MUX_E2E_ASSETS_DIR") {
        let candidate = Path::new(&override_dir).join(asset.repo_relative_path);
        if let Ok(content) = std::fs::read_to_string(&candidate) {
            return content;
        }
    }
    asset.contents.to_owned()
}

pub(crate) fn rewrite_hooks_json(value: Value, prefix: &str) -> Value {
    match value {
        Value::Object(mut map) => {
            for (_, v) in &mut map {
                let taken = std::mem::replace(v, Value::Null);
                *v = rewrite_hooks_json(taken, prefix);
            }
            if let Some(Value::String(cmd)) = map.get("command")
                && let Some(rest) = cmd.strip_prefix("agentelegraph hook")
            {
                map.insert(
                    "command".to_owned(),
                    Value::String(format!("{prefix}{rest}")),
                );
            }
            Value::Object(map)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| rewrite_hooks_json(item, prefix))
                .collect(),
        ),
        other @ (Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)) => other,
    }
}

pub(super) fn rewrite_hooks_str(raw_json: &str, broker_bin: &str) -> Result<String, DriverError> {
    let parsed: Value = serde_json::from_str(raw_json)
        .map_err(|err| DriverError::Runtime(format!("parse hooks JSON template: {err}")))?;
    let hook_prefix = format_shell_command(broker_bin, &["hook".to_owned()]);
    let rewritten = rewrite_hooks_json(parsed, &hook_prefix);
    to_pretty_json(&rewritten)
}

pub(crate) fn peer_xdg_state_dir(run_dir: &Path, role: &str) -> PathBuf {
    run_dir.join(format!("xdg-state-{role}"))
}

pub(crate) fn peer_xdg_cache_dir(run_dir: &Path, role: &str) -> PathBuf {
    run_dir.join(format!("xdg-cache-{role}"))
}

pub(crate) fn peer_mock_state_file(run_dir: &Path, role: &str) -> PathBuf {
    run_dir.join(format!("config/mock-state-{role}.json"))
}

pub(crate) fn codex_mcp_config_override(
    transport: TransportArg,
    broker_bin: &str,
    mcp_url: &str,
) -> Result<String, DriverError> {
    match transport {
        TransportArg::DirectHttp => {
            let quoted_url = serde_json::to_string(mcp_url)
                .map_err(|err| DriverError::Runtime(err.to_string()))?;
            Ok(format!("mcp_servers.agentelegraph.url={quoted_url}"))
        }
        TransportArg::StdioProxy => {
            let quoted_bin = serde_json::to_string(broker_bin)
                .map_err(|err| DriverError::Runtime(err.to_string()))?;
            let proxy_args = agentelegraph::setup::proxy_args_for_broker_url(mcp_url);
            let args_toml = serde_json::to_string(&proxy_args)
                .map_err(|err| DriverError::Runtime(err.to_string()))?;
            Ok(format!(
                "mcp_servers.agentelegraph={{command={quoted_bin},args={args_toml}}}"
            ))
        }
    }
}

pub(crate) fn op_ensure_config_peer(
    cfg: &RunConfig,
    peer: &DesiredPeerSpec,
    broker_bin: &str,
) -> Result<(), DriverError> {
    let port = read_broker_port(&cfg.run_dir)
        .ok_or_else(|| DriverError::Runtime("broker.port missing".to_owned()))?;
    let mcp_url = format!("http://127.0.0.1:{port}/mcp");
    let work_dir = peer.work_dir.as_path();
    let work_dir_str = work_dir.display().to_string();
    let setup_transport = cfg.transport.to_setup_mode();

    std::fs::create_dir_all(work_dir).map_err(|err| {
        DriverError::Runtime(format!("create work_dir {}: {err}", work_dir.display()))
    })?;

    if cfg.scenario == Scenario::Live {
        if !work_dir.join(".git").is_dir() {
            let out = Command::new("git")
                .args(["-C", &work_dir_str, "init", "--quiet"])
                .output()
                .map_err(|err| DriverError::Runtime(format!("git init {work_dir_str}: {err}")))?;
            if !out.status.success() {
                return Err(DriverError::Runtime(format!(
                    "git init failed in {work_dir_str}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
        }

        create_private_dir(&peer_xdg_state_dir(&cfg.run_dir, &peer.role))?;
        create_private_dir(&peer_xdg_cache_dir(&cfg.run_dir, &peer.role))?;

        let PeerHarness::Live(harness) = peer.harness else {
            return Err(DriverError::Runtime(
                "unsupported live harness: mock".to_owned(),
            ));
        };

        let skill_md = read_asset(SHARED_SKILL_MD);
        let staged_files =
            harness
                .adapter()
                .plan_mux_e2e_staging(&cfg.run_dir, work_dir, &peer.role);

        for staged in staged_files {
            if let Some(parent) = staged.destination.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| DriverError::Runtime(err.to_string()))?;
            }
            let content = match staged.kind {
                MuxE2eStagedAssetKind::Verbatim(asset) => read_asset(asset),
                MuxE2eStagedAssetKind::RenderedMcp { asset, schema } => {
                    let raw = read_asset(asset);
                    agentelegraph::setup::render_mcp_config(
                        &raw,
                        broker_bin,
                        &mcp_url,
                        setup_transport,
                        schema,
                    )
                }
                MuxE2eStagedAssetKind::RewrittenHooks(asset) => {
                    let raw = read_asset(asset);
                    rewrite_hooks_str(&raw, broker_bin)?
                }
                MuxE2eStagedAssetKind::SkillMd => skill_md.clone(),
                MuxE2eStagedAssetKind::OpenCodeRemoteMcpConfig => to_pretty_json(&json!({
                    "mcp": {
                        "agentelegraph": {
                            "type": "remote",
                            "url": mcp_url,
                            "enabled": true
                        }
                    }
                }))?,
            };
            agentelegraph::util::fs::write_atomic(&staged.destination, content.as_bytes())
                .map_err(|err| DriverError::Runtime(err.to_string()))?;
        }
    }

    let marker = json!({
        "role": peer.role,
        "harness": peer.harness,
        "session_id": peer.session_id,
        "transport": cfg.transport.as_str(),
        "mcp_url": mcp_url,
        "work_dir": peer.work_dir,
    });
    let marker_payload = format!("{}\n", to_pretty_json(&marker)?);
    agentelegraph::util::fs::write_atomic(&peer.config_marker, marker_payload.as_bytes()).map_err(
        |err| DriverError::Runtime(format!("write {}: {err}", peer.config_marker.display())),
    )?;
    Ok(())
}
