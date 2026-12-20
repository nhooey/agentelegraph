//! Effective configuration value invariant validation.

use std::net::IpAddr;

use crate::core::{
    MAX_ACK_TIMEOUT_SECONDS, SessionId, validate_policy_selector, validate_role_name,
};

use super::model::{
    AppConfig, ConfigError, ConfigParseError, ExternalPluginConfig,
    MIN_UNREAD_ALERT_POLL_INTERVAL_MS, MultiplexerPluginConfig, PolicyConfig, StaticIdentityConfig,
    StorageBackendConfig,
};

pub(super) fn validate_config(config: &AppConfig) -> Result<(), ConfigError> {
    if let Err(err) = config.server.host.parse::<IpAddr>() {
        return Err(ConfigError::InvalidValue {
            key: "server.host".to_owned(),
            value: config.server.host.clone(),
            reason: "must be a valid IPv4 or IPv6 address".to_owned(),
            source: Some(ConfigParseError::Addr(err)),
        });
    }
    if config.server.port == 0 {
        return Err(ConfigError::InvalidValue {
            key: "server.port".to_owned(),
            value: config.server.port.to_string(),
            reason: "must be in 1..=65535".to_owned(),
            source: None,
        });
    }
    if !config.server.mcp_path.starts_with('/') || config.server.mcp_path.len() < 2 {
        return Err(ConfigError::InvalidValue {
            key: "server.mcp_path".to_owned(),
            value: config.server.mcp_path.clone(),
            reason: "must start with \"/\" and be non-empty".to_owned(),
            source: None,
        });
    }
    if config.storage.db_path.trim().is_empty() {
        return Err(ConfigError::InvalidValue {
            key: "storage.db_path".to_owned(),
            value: config.storage.db_path.clone(),
            reason: "must not be empty".to_owned(),
            source: None,
        });
    }
    if config.storage.busy_timeout_ms == 0 {
        return Err(ConfigError::InvalidValue {
            key: "storage.busy_timeout_ms".to_owned(),
            value: config.storage.busy_timeout_ms.to_string(),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    if config.sessions.ttl_seconds == 0 {
        return Err(ConfigError::InvalidValue {
            key: "sessions.ttl_seconds".to_owned(),
            value: config.sessions.ttl_seconds.to_string(),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    validate_static_identities(&config.sessions.identities)?;
    if config.messages.default_ack_timeout_seconds == 0 {
        return Err(invalid_value(
            "messages.default_ack_timeout_seconds",
            "0",
            "must be >= 1",
        ));
    }
    if config.messages.default_ack_timeout_seconds > MAX_ACK_TIMEOUT_SECONDS {
        return Err(invalid_value(
            "messages.default_ack_timeout_seconds",
            config.messages.default_ack_timeout_seconds.to_string(),
            format!("must be <= {MAX_ACK_TIMEOUT_SECONDS}"),
        ));
    }
    if config.messages.max_delivery_attempts == 0 {
        return Err(invalid_value(
            "messages.max_delivery_attempts",
            "0",
            "must be >= 1",
        ));
    }
    if config.messages.unread_alert_poll_interval_ms < MIN_UNREAD_ALERT_POLL_INTERVAL_MS {
        return Err(invalid_value(
            "messages.unread_alert_poll_interval_ms",
            config.messages.unread_alert_poll_interval_ms.to_string(),
            format!("must be >= {MIN_UNREAD_ALERT_POLL_INTERVAL_MS}"),
        ));
    }
    for (key, value) in [
        ("display.register_prefix", &config.display.register_prefix),
        ("display.inbound_prefix", &config.display.inbound_prefix),
        ("display.outbound_prefix", &config.display.outbound_prefix),
        ("display.sessions_prefix", &config.display.sessions_prefix),
        (
            "display.unread_alert_prefix",
            &config.display.unread_alert_prefix,
        ),
    ] {
        if value.trim().is_empty() {
            return Err(invalid_value(key, value.clone(), "must not be empty"));
        }
    }
    if (config.display.underline_headers || config.display.frame_body)
        && config.display.underline_char.chars().count() != 1
    {
        return Err(ConfigError::InvalidValue {
            key: "display.underline_char".to_owned(),
            value: config.display.underline_char.clone(),
            reason:
                "must be a single character when display.underline_headers or display.frame_body is true"
                    .to_owned(),
            source: None,
        });
    }
    if config.display.rule_max_width < 20 {
        return Err(ConfigError::InvalidValue {
            key: "display.rule_max_width".to_owned(),
            value: config.display.rule_max_width.to_string(),
            reason: "must be >= 20".to_owned(),
            source: None,
        });
    }
    if config.display.rule_fallback_width < 20 {
        return Err(ConfigError::InvalidValue {
            key: "display.rule_fallback_width".to_owned(),
            value: config.display.rule_fallback_width.to_string(),
            reason: "must be >= 20".to_owned(),
            source: None,
        });
    }
    if config.display.outbound_unread_max_items == 0 {
        return Err(invalid_value(
            "display.outbound_unread_max_items",
            "0",
            "must be >= 1",
        ));
    }
    if config.proxy.reconnect_timeout_seconds == 0 {
        return Err(ConfigError::InvalidValue {
            key: "proxy.reconnect_timeout_seconds".to_owned(),
            value: config.proxy.reconnect_timeout_seconds.to_string(),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    if config.proxy.initial_backoff_ms == 0 {
        return Err(ConfigError::InvalidValue {
            key: "proxy.initial_backoff_ms".to_owned(),
            value: config.proxy.initial_backoff_ms.to_string(),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    if config.proxy.max_backoff_ms < config.proxy.initial_backoff_ms {
        return Err(ConfigError::InvalidValue {
            key: "proxy.max_backoff_ms".to_owned(),
            value: config.proxy.max_backoff_ms.to_string(),
            reason: "must be >= proxy.initial_backoff_ms".to_owned(),
            source: None,
        });
    }
    validate_plugins_config(config)?;
    validate_policy_config(&config.policy)?;
    Ok(())
}

fn invalid_value(
    key: impl Into<String>,
    value: impl Into<String>,
    reason: impl Into<String>,
) -> ConfigError {
    ConfigError::InvalidValue {
        key: key.into(),
        value: value.into(),
        reason: reason.into(),
        source: None,
    }
}

fn unknown_alias_reason<'a>(map_path: &str, aliases: impl Iterator<Item = &'a String>) -> String {
    let available: Vec<&str> = aliases.map(String::as_str).collect();
    if available.is_empty() {
        format!("unknown alias; no aliases are defined in `{map_path}`")
    } else {
        format!(
            "unknown alias; available aliases in `{map_path}`: {}",
            available.join(", ")
        )
    }
}

fn validate_plugins_config(config: &AppConfig) -> Result<(), ConfigError> {
    let storage_backend = &config.plugins.storage.backend;
    if storage_backend.trim().is_empty() {
        return Err(invalid_value(
            "plugins.storage.backend",
            storage_backend.clone(),
            "must not be empty",
        ));
    }
    if !config
        .plugins
        .storage
        .backends
        .contains_key(storage_backend)
    {
        return Err(invalid_value(
            "plugins.storage.backend",
            storage_backend.clone(),
            unknown_alias_reason(
                "plugins.storage.backends",
                config.plugins.storage.backends.keys(),
            ),
        ));
    }

    for (alias, backend) in &config.plugins.storage.backends {
        let prefix = format!("plugins.storage.backends.{alias}");
        match backend {
            StorageBackendConfig::Sqlite { options } => {
                if options.db_path.trim().is_empty() {
                    return Err(invalid_value(
                        format!("{prefix}.options.db_path"),
                        options.db_path.clone(),
                        "must not be empty",
                    ));
                }
                if options.busy_timeout_ms == 0 {
                    return Err(invalid_value(
                        format!("{prefix}.options.busy_timeout_ms"),
                        options.busy_timeout_ms.to_string(),
                        "must be >= 1",
                    ));
                }
            }
            StorageBackendConfig::External(ext) => {
                validate_external_plugin_values(ext, &prefix)?;
            }
        }
    }

    for (idx, alias) in config.plugins.multiplexer.order.iter().enumerate() {
        let key = format!("plugins.multiplexer.order[{idx}]");
        if alias.trim().is_empty() {
            return Err(invalid_value(key, alias.clone(), "must not be empty"));
        }
        if !config.plugins.multiplexer.plugins.contains_key(alias) {
            return Err(invalid_value(
                key,
                alias.clone(),
                unknown_alias_reason(
                    "plugins.multiplexer.plugins",
                    config.plugins.multiplexer.plugins.keys(),
                ),
            ));
        }
    }

    for (alias, plugin) in &config.plugins.multiplexer.plugins {
        let prefix = format!("plugins.multiplexer.plugins.{alias}");
        match plugin {
            MultiplexerPluginConfig::External(ext) => {
                validate_external_plugin_values(ext, &prefix)?;
            }
        }
    }

    Ok(())
}

fn validate_static_identities(
    identities: &std::collections::BTreeMap<String, StaticIdentityConfig>,
) -> Result<(), ConfigError> {
    for (raw_id, identity) in identities {
        let prefix = format!("sessions.identities.{raw_id}");
        let parsed = SessionId::parse(raw_id)
            .map_err(|err| invalid_value(&prefix, raw_id.clone(), err.to_string()))?;
        if parsed.as_str() != raw_id {
            return Err(invalid_value(
                &prefix,
                raw_id.clone(),
                "session_id key must not have leading or trailing whitespace",
            ));
        }

        match (&identity.secret_env, &identity.secret_file) {
            (None, None) => {
                return Err(invalid_value(
                    &prefix,
                    raw_id.clone(),
                    "must specify exactly one of `secret_env` or `secret_file`",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(invalid_value(
                    &prefix,
                    raw_id.clone(),
                    "must specify only one of `secret_env` or `secret_file`, not both",
                ));
            }
            (Some(env_var), None) => {
                if env_var.trim().is_empty() {
                    return Err(invalid_value(
                        format!("{prefix}.secret_env"),
                        env_var.clone(),
                        "must not be empty",
                    ));
                }
                if env_var
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '=')
                {
                    return Err(invalid_value(
                        format!("{prefix}.secret_env"),
                        env_var.clone(),
                        "must be a valid environment variable name",
                    ));
                }
            }
            (None, Some(path)) => {
                if path.as_os_str().is_empty()
                    || path.to_str().is_some_and(|raw| raw.trim().is_empty())
                {
                    return Err(invalid_value(
                        format!("{prefix}.secret_file"),
                        path.display().to_string(),
                        "must not be empty",
                    ));
                }
            }
        }

        for (role_idx, role_name) in identity.roles.iter().enumerate() {
            if let Err(reason) = validate_role_name(role_name) {
                return Err(invalid_value(
                    format!("{prefix}.roles[{role_idx}]"),
                    role_name.clone(),
                    reason,
                ));
            }
        }
    }
    Ok(())
}

fn validate_external_plugin_values(
    ext: &ExternalPluginConfig,
    prefix: &str,
) -> Result<(), ConfigError> {
    if ext.command.trim().is_empty() {
        return Err(ConfigError::InvalidValue {
            key: format!("{prefix}.command"),
            value: ext.command.clone(),
            reason: "must not be empty".to_owned(),
            source: None,
        });
    }
    if ext.timeout_ms == Some(0) {
        return Err(ConfigError::InvalidValue {
            key: format!("{prefix}.timeout_ms"),
            value: "0".to_owned(),
            reason: "must be >= 1".to_owned(),
            source: None,
        });
    }
    Ok(())
}

fn validate_policy_config(policy: &PolicyConfig) -> Result<(), ConfigError> {
    for (idx, grant) in policy.grants.iter().enumerate() {
        let prefix = format!("policy.grants[{idx}]");
        if grant.from.is_empty() {
            return Err(invalid_value(
                format!("{prefix}.from"),
                "[]",
                "must contain at least one sender selector",
            ));
        }
        if grant.to.is_empty() {
            return Err(invalid_value(
                format!("{prefix}.to"),
                "[]",
                "must contain at least one recipient selector",
            ));
        }
        for (from_idx, selector) in grant.from.iter().enumerate() {
            if let Err(reason) = validate_policy_selector(selector) {
                return Err(invalid_value(
                    format!("{prefix}.from[{from_idx}]"),
                    selector.clone(),
                    reason,
                ));
            }
        }
        for (to_idx, selector) in grant.to.iter().enumerate() {
            if let Err(reason) = validate_policy_selector(selector) {
                return Err(invalid_value(
                    format!("{prefix}.to[{to_idx}]"),
                    selector.clone(),
                    reason,
                ));
            }
        }
    }
    Ok(())
}
