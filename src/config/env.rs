//! Environment variable extraction and typed parsing for configuration overrides.

use std::collections::BTreeMap;

use super::model::{ConfigError, ConfigParseError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EnvValueKind {
    String,
    U64,
    Bool,
}

fn parse_env_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn parse_env_value(
    kind: EnvValueKind,
    key: &str,
    var: &str,
    raw: &str,
) -> Result<serde_yaml_ng::Value, ConfigError> {
    match kind {
        EnvValueKind::String => Ok(serde_yaml_ng::Value::String(raw.to_owned())),
        EnvValueKind::U64 => raw
            .parse::<u64>()
            .map(|n| serde_yaml_ng::Value::Number(serde_yaml_ng::Number::from(n)))
            .map_err(|err| ConfigError::InvalidValue {
                key: key.to_owned(),
                value: raw.to_owned(),
                source_label: format!("env: {var}"),
                reason: "must be a non-negative integer".to_owned(),
                source: Some(ConfigParseError::Int(err)),
            }),
        EnvValueKind::Bool => parse_env_bool(raw)
            .map(serde_yaml_ng::Value::Bool)
            .ok_or_else(|| ConfigError::InvalidValue {
                key: key.to_owned(),
                value: raw.to_owned(),
                source_label: format!("env: {var}"),
                reason: "must be a boolean (true, false, 1, or 0)".to_owned(),
                source: None,
            }),
    }
}

pub(super) fn collect_env_overrides_with_mapping(
    env_vars: &BTreeMap<String, String>,
    mapping: &[(&str, &str, EnvValueKind)],
) -> Result<Vec<(String, serde_yaml_ng::Value, String)>, ConfigError> {
    mapping
        .iter()
        .filter_map(|(var, key, kind)| {
            env_vars.get(*var).map(|raw| {
                let parsed = parse_env_value(*kind, key, var, raw)?;
                Ok(((*key).to_owned(), parsed, (*var).to_owned()))
            })
        })
        .collect()
}

pub(super) fn collect_env_overrides(
    env_vars: &BTreeMap<String, String>,
) -> Result<Vec<(String, serde_yaml_ng::Value, String)>, ConfigError> {
    let mapping: [(&str, &str, EnvValueKind); 12] = [
        (
            "AGENTELEGRAPH_SERVER_HOST",
            "server.host",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_SERVER_PORT",
            "server.port",
            EnvValueKind::U64,
        ),
        (
            "AGENTELEGRAPH_SERVER_MCP_PATH",
            "server.mcp_path",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_STORAGE_DB_PATH",
            "storage.db_path",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_STORAGE_BUSY_TIMEOUT_MS",
            "storage.busy_timeout_ms",
            EnvValueKind::U64,
        ),
        (
            "AGENTELEGRAPH_SESSIONS_TTL_SECONDS",
            "sessions.ttl_seconds",
            EnvValueKind::U64,
        ),
        (
            "AGENTELEGRAPH_SESSIONS_MAX_WAIT_SECONDS",
            "sessions.max_wait_seconds",
            EnvValueKind::U64,
        ),
        (
            "AGENTELEGRAPH_LOGGING_LEVEL",
            "logging.level",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_LAUNCH_PROMPT_NAME",
            "launch.prompt_name",
            EnvValueKind::String,
        ),
        (
            "AGENTELEGRAPH_LAUNCH_NAME_SHORTHAND",
            "launch.name_shorthand",
            EnvValueKind::Bool,
        ),
        (
            "AGENTELEGRAPH_LAUNCH_SYNC_MUX_TITLE",
            "launch.sync_mux_title",
            EnvValueKind::Bool,
        ),
        (
            "AGENTELEGRAPH_LAUNCH_SYNC_CMUX_WORKSPACE",
            "launch.sync_cmux_workspace",
            EnvValueKind::Bool,
        ),
    ];

    collect_env_overrides_with_mapping(env_vars, &mapping)
}
