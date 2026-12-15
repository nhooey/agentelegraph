//! Effective configuration value invariant validation.

use std::net::IpAddr;

use super::model::{
    AppConfig, ConfigError, ConfigParseError, ExternalPluginConfig, MultiplexerPluginConfig,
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
    Ok(())
}

fn validate_plugins_config(config: &AppConfig) -> Result<(), ConfigError> {
    if config.plugins.storage.backend.trim().is_empty() {
        return Err(ConfigError::InvalidValue {
            key: "plugins.storage.backend".to_owned(),
            value: config.plugins.storage.backend.clone(),
            reason: "must not be empty".to_owned(),
            source: None,
        });
    }

    for (alias, backend) in &config.plugins.storage.backends {
        let prefix = format!("plugins.storage.backends.{alias}");
        match backend {
            StorageBackendConfig::Sqlite { options } => {
                if options.db_path.trim().is_empty() {
                    return Err(ConfigError::InvalidValue {
                        key: format!("{prefix}.options.db_path"),
                        value: options.db_path.clone(),
                        reason: "must not be empty".to_owned(),
                        source: None,
                    });
                }
                if options.busy_timeout_ms == 0 {
                    return Err(ConfigError::InvalidValue {
                        key: format!("{prefix}.options.busy_timeout_ms"),
                        value: options.busy_timeout_ms.to_string(),
                        reason: "must be >= 1".to_owned(),
                        source: None,
                    });
                }
            }
            StorageBackendConfig::External(ext) => {
                validate_external_plugin_values(ext, &prefix)?;
            }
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
