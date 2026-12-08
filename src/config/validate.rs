//! Known-key validation, Levenshtein typo suggestions, and effective value invariants.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use super::model::{AppConfig, ConfigError, ConfigParseError, ConfigSource};

/// Canonical dot-separated keys defined by the configuration schema.
pub const KNOWN_KEYS: &[&str] = &[
    "server.host",
    "server.port",
    "server.mcp_path",
    "storage.db_path",
    "storage.busy_timeout_ms",
    "sessions.ttl_seconds",
    "sessions.max_wait_seconds",
    "logging.level",
    "display.register_prefix",
    "display.inbound_prefix",
    "display.outbound_prefix",
    "display.sessions_prefix",
    "display.session_emoji",
    "display.thread_emoji",
    "display.sequence_emoji",
    "display.field_connector",
    "display.group_separator",
    "display.quote_thread",
    "display.underline_headers",
    "display.underline_char",
    "display.frame_body",
    "display.rule_max_width",
    "display.rule_fallback_width",
    "launch.prompt_name",
    "launch.name_shorthand",
    "launch.sync_mux_title",
    "launch.sync_cmux_workspace",
];

const MAX_SUGGESTION_DISTANCE: usize = 4;

pub(super) fn validate_keys(
    mapping: &serde_yaml_ng::Mapping,
    source_label: &str,
) -> Result<(), ConfigError> {
    let known: BTreeSet<&str> = KNOWN_KEYS.iter().copied().collect();
    let sections: BTreeSet<&str> = KNOWN_KEYS
        .iter()
        .filter_map(|key| key.split('.').next())
        .collect();

    for (raw_key, value) in mapping {
        let Some(key) = raw_key.as_str() else {
            return Err(ConfigError::Parse {
                source_label: source_label.to_owned(),
                message: "expected string key in YAML mapping".to_owned(),
            });
        };
        match value {
            serde_yaml_ng::Value::Mapping(sub) => {
                if !sections.contains(key) {
                    return Err(unknown_key_error(key, source_label, &known));
                }
                for (raw_sub_key, sub_val) in sub {
                    let Some(sub_key) = raw_sub_key.as_str() else {
                        return Err(ConfigError::Parse {
                            source_label: source_label.to_owned(),
                            message: format!("expected string key under section {key:?}"),
                        });
                    };
                    let dotted = format!("{key}.{sub_key}");
                    if sub_val.is_mapping() || !known.contains(dotted.as_str()) {
                        return Err(unknown_key_error(&dotted, source_label, &known));
                    }
                }
            }
            serde_yaml_ng::Value::Null => {
                if !sections.contains(key) {
                    return Err(unknown_key_error(key, source_label, &known));
                }
            }
            serde_yaml_ng::Value::String(_)
            | serde_yaml_ng::Value::Number(_)
            | serde_yaml_ng::Value::Bool(_)
            | serde_yaml_ng::Value::Sequence(_)
            | serde_yaml_ng::Value::Tagged(_) => {
                return Err(unknown_key_error(key, source_label, &known));
            }
        }
    }
    Ok(())
}

fn unknown_key_error(key: &str, source_label: &str, known: &BTreeSet<&str>) -> ConfigError {
    let closest = known
        .iter()
        .map(|candidate| (*candidate, levenshtein(key, candidate)))
        .min_by_key(|(_, dist)| *dist)
        .filter(|(_, dist)| *dist <= MAX_SUGGESTION_DISTANCE)
        .map(|(candidate, _)| candidate);
    let suggestion = match closest {
        Some(candidate) => format!("; did you mean {candidate:?}?"),
        None => String::new(),
    };
    ConfigError::UnknownKey {
        key: key.to_owned(),
        source_label: source_label.to_owned(),
        suggestion,
    }
}

pub(super) fn validate_config(
    config: &AppConfig,
    provenance: &BTreeMap<String, ConfigSource>,
) -> Result<(), ConfigError> {
    let source_of = |key: &str| {
        provenance
            .get(key)
            .map_or_else(|| "defaults".to_owned(), ToString::to_string)
    };

    if let Err(err) = config.server.host.parse::<IpAddr>() {
        return Err(ConfigError::InvalidValue {
            key: "server.host".to_owned(),
            value: config.server.host.clone(),
            source_label: source_of("server.host"),
            reason: "must be a valid IPv4 or IPv6 address".to_owned(),
            source: Some(ConfigParseError::Addr(err)),
        });
    }
    if config.server.port == 0 {
        return Err(ConfigError::InvalidValue {
            key: "server.port".to_owned(),
            value: config.server.port.to_string(),
            source_label: source_of("server.port"),
            reason: "must be in 1..=65535".to_owned(),
            source: None,
        });
    }
    if !config.server.mcp_path.starts_with('/') || config.server.mcp_path.len() < 2 {
        return Err(ConfigError::InvalidValue {
            key: "server.mcp_path".to_owned(),
            value: config.server.mcp_path.clone(),
            source_label: source_of("server.mcp_path"),
            reason: "must start with \"/\" and be non-empty".to_owned(),
            source: None,
        });
    }
    if config.storage.db_path.trim().is_empty() {
        return Err(ConfigError::InvalidValue {
            key: "storage.db_path".to_owned(),
            value: config.storage.db_path.clone(),
            source_label: source_of("storage.db_path"),
            reason: "must not be empty".to_owned(),
            source: None,
        });
    }
    if config.storage.busy_timeout_ms == 0 {
        return Err(ConfigError::InvalidValue {
            key: "storage.busy_timeout_ms".to_owned(),
            value: config.storage.busy_timeout_ms.to_string(),
            source_label: source_of("storage.busy_timeout_ms"),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    if config.sessions.ttl_seconds == 0 {
        return Err(ConfigError::InvalidValue {
            key: "sessions.ttl_seconds".to_owned(),
            value: config.sessions.ttl_seconds.to_string(),
            source_label: source_of("sessions.ttl_seconds"),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    for (key, value) in [
        ("display.register_prefix", &config.display.register_prefix),
        ("display.inbound_prefix", &config.display.inbound_prefix),
        ("display.outbound_prefix", &config.display.outbound_prefix),
        ("display.sessions_prefix", &config.display.sessions_prefix),
    ] {
        if value.trim().is_empty() {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                value: value.clone(),
                source_label: source_of(key),
                reason: "must not be empty".to_owned(),
                source: None,
            });
        }
    }
    if (config.display.underline_headers || config.display.frame_body)
        && config.display.underline_char.chars().count() != 1
    {
        return Err(ConfigError::InvalidValue {
            key: "display.underline_char".to_owned(),
            value: config.display.underline_char.clone(),
            source_label: source_of("display.underline_char"),
            reason: "must be a single character when display.underline_headers or display.frame_body is true".to_owned(),
            source: None,
        });
    }
    if config.display.rule_max_width < 20 {
        return Err(ConfigError::InvalidValue {
            key: "display.rule_max_width".to_owned(),
            value: config.display.rule_max_width.to_string(),
            source_label: source_of("display.rule_max_width"),
            reason: "must be >= 20".to_owned(),
            source: None,
        });
    }
    if config.display.rule_fallback_width < 20 {
        return Err(ConfigError::InvalidValue {
            key: "display.rule_fallback_width".to_owned(),
            value: config.display.rule_fallback_width.to_string(),
            source_label: source_of("display.rule_fallback_width"),
            reason: "must be >= 20".to_owned(),
            source: None,
        });
    }
    Ok(())
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b_chars: Vec<char> = b.chars().collect();
    let initial: Vec<usize> = (0..=b_chars.len()).collect();
    a.chars()
        .enumerate()
        .fold(initial, |prev, (i, ac)| {
            let mut row = Vec::with_capacity(b_chars.len() + 1);
            row.push(i + 1);
            for (j, bc) in b_chars.iter().enumerate() {
                let cost = usize::from(ac != *bc);
                let del = prev[j + 1] + 1;
                let ins = row[j] + 1;
                let sub = prev[j] + cost;
                row.push(del.min(ins).min(sub));
            }
            row
        })
        .pop()
        .unwrap_or(0)
}
