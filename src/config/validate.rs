//! Known-key validation, Levenshtein typo suggestions, and effective value invariants.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use super::model::{
    AppConfig, ConfigError, ConfigParseError, ConfigSource, ExternalPluginConfig,
    MultiplexerPluginConfig, StorageBackendConfig,
};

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
    "plugins.storage.backend",
    "plugins.storage.backends.sqlite.kind",
    "plugins.storage.backends.sqlite.options.db_path",
    "plugins.storage.backends.sqlite.options.busy_timeout_ms",
    "plugins.multiplexer.sync_title",
    "plugins.multiplexer.fallback",
    "plugins.multiplexer.order",
    "plugins.multiplexer.plugins.cmux.kind",
    "plugins.multiplexer.plugins.cmux.command",
    "plugins.multiplexer.plugins.cmux.args",
    "plugins.multiplexer.plugins.cmux.timeout_ms",
    "plugins.multiplexer.plugins.cmux.startup",
    "plugins.multiplexer.plugins.cmux.restart_policy",
    "plugins.multiplexer.plugins.cmux.options.sync_workspace",
    "plugins.multiplexer.plugins.tmux.kind",
    "plugins.multiplexer.plugins.tmux.command",
    "plugins.multiplexer.plugins.tmux.args",
    "plugins.multiplexer.plugins.tmux.timeout_ms",
    "plugins.multiplexer.plugins.tmux.startup",
    "plugins.multiplexer.plugins.tmux.restart_policy",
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
                if key == "plugins" {
                    validate_plugins_keys(sub, source_label)?;
                    continue;
                }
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

fn validate_plugins_keys(
    mapping: &serde_yaml_ng::Mapping,
    source_label: &str,
) -> Result<(), ConfigError> {
    let domain_candidates: BTreeSet<&str> = ["plugins.storage", "plugins.multiplexer"]
        .into_iter()
        .collect();

    for (raw_key, value) in mapping {
        let Some(domain) = raw_key.as_str() else {
            return Err(ConfigError::Parse {
                source_label: source_label.to_owned(),
                message: "expected string key under section \"plugins\"".to_owned(),
            });
        };
        let dotted = format!("plugins.{domain}");
        match (domain, value) {
            ("storage", serde_yaml_ng::Value::Mapping(sub)) => {
                validate_storage_plugin_domain_keys(sub, source_label)?;
            }
            ("multiplexer", serde_yaml_ng::Value::Mapping(sub)) => {
                validate_multiplexer_plugin_domain_keys(sub, source_label)?;
            }
            ("storage" | "multiplexer", serde_yaml_ng::Value::Null) => {}
            _ => return Err(unknown_key_error(&dotted, source_label, &domain_candidates)),
        }
    }
    Ok(())
}

fn validate_storage_plugin_domain_keys(
    mapping: &serde_yaml_ng::Mapping,
    source_label: &str,
) -> Result<(), ConfigError> {
    let candidates: BTreeSet<&str> = ["plugins.storage.backend", "plugins.storage.backends"]
        .into_iter()
        .collect();

    for (raw_key, value) in mapping {
        let Some(key) = raw_key.as_str() else {
            return Err(ConfigError::Parse {
                source_label: source_label.to_owned(),
                message: "expected string key under section \"plugins.storage\"".to_owned(),
            });
        };
        let dotted = format!("plugins.storage.{key}");
        match (key, value) {
            ("backend", value) if !value.is_mapping() => {}
            ("backends", serde_yaml_ng::Value::Mapping(backends)) => {
                for (raw_alias, backend_val) in backends {
                    let Some(alias) = raw_alias.as_str() else {
                        return Err(ConfigError::Parse {
                            source_label: source_label.to_owned(),
                            message: "expected string alias under \"plugins.storage.backends\""
                                .to_owned(),
                        });
                    };
                    let prefix = format!("plugins.storage.backends.{alias}");
                    match backend_val {
                        serde_yaml_ng::Value::Mapping(entry) => {
                            validate_storage_backend_entry_keys(
                                alias,
                                entry,
                                &prefix,
                                source_label,
                            )?;
                        }
                        serde_yaml_ng::Value::Null => {}
                        serde_yaml_ng::Value::Bool(_)
                        | serde_yaml_ng::Value::Number(_)
                        | serde_yaml_ng::Value::String(_)
                        | serde_yaml_ng::Value::Sequence(_)
                        | serde_yaml_ng::Value::Tagged(_) => {
                            return Err(ConfigError::Schema {
                                message: format!("expected mapping for {prefix:?}"),
                            });
                        }
                    }
                }
            }
            ("backends", serde_yaml_ng::Value::Null) => {}
            _ => return Err(unknown_key_error(&dotted, source_label, &candidates)),
        }
    }
    Ok(())
}

fn validate_storage_backend_entry_keys(
    alias: &str,
    entry: &serde_yaml_ng::Mapping,
    prefix: &str,
    source_label: &str,
) -> Result<(), ConfigError> {
    let explicit_kind = entry
        .get(serde_yaml_ng::Value::String("kind".to_owned()))
        .and_then(serde_yaml_ng::Value::as_str);
    let is_sqlite =
        explicit_kind == Some("sqlite") || (explicit_kind.is_none() && alias == "sqlite");

    if is_sqlite {
        let candidates_owned: Vec<String> = ["kind", "options"]
            .into_iter()
            .map(|k| format!("{prefix}.{k}"))
            .collect();
        let candidates: BTreeSet<&str> = candidates_owned.iter().map(String::as_str).collect();
        for (raw_key, value) in entry {
            let Some(key) = raw_key.as_str() else {
                return Err(ConfigError::Parse {
                    source_label: source_label.to_owned(),
                    message: format!("expected string key under {prefix:?}"),
                });
            };
            let dotted = format!("{prefix}.{key}");
            match (key, value) {
                ("kind", value) if !value.is_mapping() => {}
                ("options", serde_yaml_ng::Value::Mapping(opts)) => {
                    validate_sqlite_options_keys(opts, &dotted, source_label)?;
                }
                ("options", serde_yaml_ng::Value::Null) => {}
                _ => return Err(unknown_key_error(&dotted, source_label, &candidates)),
            }
        }
        Ok(())
    } else {
        validate_external_plugin_entry_keys(entry, prefix, source_label)
    }
}

fn validate_sqlite_options_keys(
    opts: &serde_yaml_ng::Mapping,
    prefix: &str,
    source_label: &str,
) -> Result<(), ConfigError> {
    let candidates_owned: Vec<String> = ["db_path", "busy_timeout_ms"]
        .into_iter()
        .map(|k| format!("{prefix}.{k}"))
        .collect();
    let candidates: BTreeSet<&str> = candidates_owned.iter().map(String::as_str).collect();

    for (raw_key, value) in opts {
        let Some(key) = raw_key.as_str() else {
            return Err(ConfigError::Parse {
                source_label: source_label.to_owned(),
                message: format!("expected string key under {prefix:?}"),
            });
        };
        let dotted = format!("{prefix}.{key}");
        if value.is_mapping() || !candidates.contains(dotted.as_str()) {
            return Err(unknown_key_error(&dotted, source_label, &candidates));
        }
    }
    Ok(())
}

fn validate_multiplexer_plugin_domain_keys(
    mapping: &serde_yaml_ng::Mapping,
    source_label: &str,
) -> Result<(), ConfigError> {
    let candidates: BTreeSet<&str> = [
        "plugins.multiplexer.sync_title",
        "plugins.multiplexer.fallback",
        "plugins.multiplexer.order",
        "plugins.multiplexer.plugins",
    ]
    .into_iter()
    .collect();

    for (raw_key, value) in mapping {
        let Some(key) = raw_key.as_str() else {
            return Err(ConfigError::Parse {
                source_label: source_label.to_owned(),
                message: "expected string key under section \"plugins.multiplexer\"".to_owned(),
            });
        };
        let dotted = format!("plugins.multiplexer.{key}");
        match (key, value) {
            ("sync_title" | "fallback" | "order", value) if !value.is_mapping() => {}
            ("plugins", serde_yaml_ng::Value::Mapping(plugins)) => {
                for (raw_alias, plugin_val) in plugins {
                    let Some(alias) = raw_alias.as_str() else {
                        return Err(ConfigError::Parse {
                            source_label: source_label.to_owned(),
                            message: "expected string alias under \"plugins.multiplexer.plugins\""
                                .to_owned(),
                        });
                    };
                    let prefix = format!("plugins.multiplexer.plugins.{alias}");
                    match plugin_val {
                        serde_yaml_ng::Value::Mapping(entry) => {
                            validate_external_plugin_entry_keys(entry, &prefix, source_label)?;
                        }
                        serde_yaml_ng::Value::Null => {}
                        serde_yaml_ng::Value::Bool(_)
                        | serde_yaml_ng::Value::Number(_)
                        | serde_yaml_ng::Value::String(_)
                        | serde_yaml_ng::Value::Sequence(_)
                        | serde_yaml_ng::Value::Tagged(_) => {
                            return Err(ConfigError::Schema {
                                message: format!("expected mapping for {prefix:?}"),
                            });
                        }
                    }
                }
            }
            ("plugins", serde_yaml_ng::Value::Null) => {}
            _ => return Err(unknown_key_error(&dotted, source_label, &candidates)),
        }
    }
    Ok(())
}

fn validate_external_plugin_entry_keys(
    entry: &serde_yaml_ng::Mapping,
    prefix: &str,
    source_label: &str,
) -> Result<(), ConfigError> {
    let candidates_owned: Vec<String> = [
        "kind",
        "command",
        "args",
        "env",
        "timeout_ms",
        "startup",
        "restart_policy",
        "options",
    ]
    .into_iter()
    .map(|k| format!("{prefix}.{k}"))
    .collect();
    let candidates: BTreeSet<&str> = candidates_owned.iter().map(String::as_str).collect();

    for (raw_key, value) in entry {
        let Some(key) = raw_key.as_str() else {
            return Err(ConfigError::Parse {
                source_label: source_label.to_owned(),
                message: format!("expected string key under {prefix:?}"),
            });
        };
        let dotted = format!("{prefix}.{key}");
        match (key, value) {
            ("kind" | "command" | "args" | "timeout_ms" | "startup" | "restart_policy", val)
                if !val.is_mapping() => {}
            // `env` and `options` are intentionally open maps: never inspect or reject plugin-specific keys.
            ("env" | "options", serde_yaml_ng::Value::Mapping(_) | serde_yaml_ng::Value::Null) => {}
            _ => return Err(unknown_key_error(&dotted, source_label, &candidates)),
        }
    }
    Ok(())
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
    validate_plugins_config(config, &source_of)?;
    Ok(())
}

fn validate_plugins_config(
    config: &AppConfig,
    source_of: &impl Fn(&str) -> String,
) -> Result<(), ConfigError> {
    if config.plugins.storage.backend.trim().is_empty() {
        return Err(ConfigError::InvalidValue {
            key: "plugins.storage.backend".to_owned(),
            value: config.plugins.storage.backend.clone(),
            source_label: source_of("plugins.storage.backend"),
            reason: "must not be empty".to_owned(),
            source: None,
        });
    }

    for (alias, backend) in &config.plugins.storage.backends {
        let prefix = format!("plugins.storage.backends.{alias}");
        match backend {
            StorageBackendConfig::Sqlite { options } => {
                if options.db_path.trim().is_empty() {
                    let key = format!("{prefix}.options.db_path");
                    return Err(ConfigError::InvalidValue {
                        source_label: source_of(&key),
                        key,
                        value: options.db_path.clone(),
                        reason: "must not be empty".to_owned(),
                        source: None,
                    });
                }
                if options.busy_timeout_ms == 0 {
                    let key = format!("{prefix}.options.busy_timeout_ms");
                    return Err(ConfigError::InvalidValue {
                        source_label: source_of(&key),
                        key,
                        value: options.busy_timeout_ms.to_string(),
                        reason: "must be >= 1".to_owned(),
                        source: None,
                    });
                }
            }
            StorageBackendConfig::External(ext) => {
                validate_external_plugin_values(ext, &prefix, source_of)?;
            }
        }
    }

    for (alias, plugin) in &config.plugins.multiplexer.plugins {
        let prefix = format!("plugins.multiplexer.plugins.{alias}");
        match plugin {
            MultiplexerPluginConfig::External(ext) => {
                validate_external_plugin_values(ext, &prefix, source_of)?;
            }
        }
    }

    Ok(())
}

fn validate_external_plugin_values(
    ext: &ExternalPluginConfig,
    prefix: &str,
    source_of: &impl Fn(&str) -> String,
) -> Result<(), ConfigError> {
    if ext.command.trim().is_empty() {
        let key = format!("{prefix}.command");
        return Err(ConfigError::InvalidValue {
            source_label: source_of(&key),
            key,
            value: ext.command.clone(),
            reason: "must not be empty".to_owned(),
            source: None,
        });
    }
    if ext.timeout_ms == Some(0) {
        let key = format!("{prefix}.timeout_ms");
        return Err(ConfigError::InvalidValue {
            source_label: source_of(&key),
            key,
            value: "0".to_owned(),
            reason: "must be >= 1".to_owned(),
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
