//! Effective configuration value invariant validation.

use std::net::IpAddr;

use crate::core::{
    BROKER_SYSTEM_SESSION_ID, MAX_ACK_TIMEOUT_SECONDS, SessionId, validate_policy_selector,
    validate_role_name,
};

use super::model::{
    AppConfig, ConfigError, ConfigParseError, ExternalPluginConfig, MAX_WAKE_COOLDOWN_SECONDS,
    MAX_WAKE_TIMEOUT_SECONDS, MIN_UNREAD_ALERT_POLL_INTERVAL_MS, MultiplexerPluginConfig,
    PolicyConfig, ServerConfig, StaticIdentityConfig, StorageBackendConfig,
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
        return Err(invalid_value(
            "server.port",
            config.server.port.to_string(),
            "must be in 1..=65535",
        ));
    }
    validate_mcp_path(&config.server.mcp_path)?;
    validate_server_security_config(&config.server)?;
    if config.storage.db_path.trim().is_empty() {
        return Err(invalid_value(
            "storage.db_path",
            config.storage.db_path.clone(),
            "must not be empty",
        ));
    }
    if config.storage.busy_timeout_ms == 0 {
        return Err(invalid_value(
            "storage.busy_timeout_ms",
            config.storage.busy_timeout_ms.to_string(),
            "must be >= 1",
        ));
    }
    if config.sessions.ttl_seconds == 0 {
        return Err(invalid_value(
            "sessions.ttl_seconds",
            config.sessions.ttl_seconds.to_string(),
            "must be >= 1",
        ));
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
        return Err(invalid_value(
            "display.underline_char",
            config.display.underline_char.clone(),
            "must be a single character when display.underline_headers or display.frame_body is true",
        ));
    }
    if config.display.rule_max_width < 20 {
        return Err(invalid_value(
            "display.rule_max_width",
            config.display.rule_max_width.to_string(),
            "must be >= 20",
        ));
    }
    if config.display.rule_fallback_width < 20 {
        return Err(invalid_value(
            "display.rule_fallback_width",
            config.display.rule_fallback_width.to_string(),
            "must be >= 20",
        ));
    }
    if config.display.outbound_unread_max_items == 0 {
        return Err(invalid_value(
            "display.outbound_unread_max_items",
            "0",
            "must be >= 1",
        ));
    }
    if config.proxy.reconnect_timeout_seconds == 0 {
        return Err(invalid_value(
            "proxy.reconnect_timeout_seconds",
            config.proxy.reconnect_timeout_seconds.to_string(),
            "must be >= 1",
        ));
    }
    if config.proxy.initial_backoff_ms == 0 {
        return Err(invalid_value(
            "proxy.initial_backoff_ms",
            config.proxy.initial_backoff_ms.to_string(),
            "must be >= 1",
        ));
    }
    if config.proxy.max_backoff_ms < config.proxy.initial_backoff_ms {
        return Err(invalid_value(
            "proxy.max_backoff_ms",
            config.proxy.max_backoff_ms.to_string(),
            "must be >= proxy.initial_backoff_ms",
        ));
    }
    validate_plugins_config(config)?;
    validate_policy_config(&config.policy)?;
    Ok(())
}

/// Reserved top-level HTTP route prefixes mounted on the broker Axum router.
const RESERVED_MCP_PATH_PREFIXES: &[&str] =
    &["healthz", "query", "sessions", "messages", "waiters"];

fn validate_mcp_path(mcp_path: &str) -> Result<(), ConfigError> {
    if !mcp_path.starts_with('/') || mcp_path.len() < 2 {
        return Err(invalid_value(
            "server.mcp_path",
            mcp_path.to_owned(),
            "must start with \"/\" and be non-empty",
        ));
    }
    if mcp_path.ends_with('/') {
        return Err(invalid_value(
            "server.mcp_path",
            mcp_path.to_owned(),
            "must not end with \"/\"",
        ));
    }

    let mut segments = mcp_path[1..].split('/');
    let Some(first_segment) = segments.next() else {
        return Err(invalid_value(
            "server.mcp_path",
            mcp_path.to_owned(),
            "must contain at least one non-empty path segment",
        ));
    };

    for segment in std::iter::once(first_segment).chain(segments) {
        if segment.is_empty() {
            return Err(invalid_value(
                "server.mcp_path",
                mcp_path.to_owned(),
                "must not contain empty path segments",
            ));
        }
        if segment == "." || segment == ".." {
            return Err(invalid_value(
                "server.mcp_path",
                mcp_path.to_owned(),
                "must not contain relative dot path segments",
            ));
        }
        if !segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        {
            return Err(invalid_value(
                "server.mcp_path",
                mcp_path.to_owned(),
                "path segments must contain only ASCII alphanumeric characters, '-', '_', or '.' (no Axum path-capture syntax or reserved URL characters)",
            ));
        }
    }

    if RESERVED_MCP_PATH_PREFIXES
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(first_segment))
    {
        return Err(invalid_value(
            "server.mcp_path",
            mcp_path.to_owned(),
            format!("must not conflict with reserved broker route prefix \"/{first_segment}\""),
        ));
    }

    Ok(())
}

fn validate_server_security_config(server: &ServerConfig) -> Result<(), ConfigError> {
    for (idx, host) in server.allowed_hosts.iter().enumerate() {
        let key = format!("server.allowed_hosts[{idx}]");
        let trimmed = host.trim();
        if trimmed.is_empty() {
            return Err(invalid_value(key, host.clone(), "must not be empty"));
        }
        if trimmed != host {
            return Err(invalid_value(
                key,
                host.clone(),
                "must not have leading or trailing whitespace",
            ));
        }
        if host.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return Err(invalid_value(
                key,
                host.clone(),
                "must not contain whitespace or control characters",
            ));
        }
    }

    for (idx, origin) in server.allowed_origins.iter().enumerate() {
        let key = format!("server.allowed_origins[{idx}]");
        let trimmed = origin.trim();
        if trimmed.is_empty() {
            return Err(invalid_value(key, origin.clone(), "must not be empty"));
        }
        if trimmed != origin {
            return Err(invalid_value(
                key,
                origin.clone(),
                "must not have leading or trailing whitespace",
            ));
        }
        if origin
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(invalid_value(
                key,
                origin.clone(),
                "must not contain whitespace or control characters",
            ));
        }
        let authority = origin
            .strip_prefix("http://")
            .or_else(|| origin.strip_prefix("https://"));
        let valid_origin = authority.is_some_and(|rest| {
            !rest.is_empty() && !rest.contains('/') && !rest.contains('?') && !rest.contains('#')
        });
        if !valid_origin {
            return Err(invalid_value(
                key,
                origin.clone(),
                "must be an http:// or https:// origin without a path, query, or fragment",
            ));
        }
    }

    match (&server.admin_token_env, &server.admin_token_file) {
        (Some(_), Some(_)) => {
            return Err(invalid_value(
                "server",
                "admin_token_env + admin_token_file",
                "must specify at most one of `admin_token_env` or `admin_token_file`, not both",
            ));
        }
        (Some(env_var), None) => {
            if env_var.trim().is_empty() {
                return Err(invalid_value(
                    "server.admin_token_env",
                    env_var.clone(),
                    "must not be empty",
                ));
            }
            if env_var
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '=')
            {
                return Err(invalid_value(
                    "server.admin_token_env",
                    env_var.clone(),
                    "must be a valid environment variable name",
                ));
            }
        }
        (None, Some(path)) => {
            if path.as_os_str().is_empty() || path.to_str().is_some_and(|raw| raw.trim().is_empty())
            {
                return Err(invalid_value(
                    "server.admin_token_file",
                    path.display().to_string(),
                    "must not be empty",
                ));
            }
            if path.as_os_str().as_encoded_bytes().contains(&0) {
                return Err(invalid_value(
                    "server.admin_token_file",
                    path.display().to_string().replace('\0', "\\0"),
                    "must not contain NUL bytes",
                ));
            }
        }
        (None, None) => {}
    }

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

/// Shared pure validation for per-identity `wake_*` configuration fields, reused by both
/// config validation and startup static-identity resolution.
///
/// Returns `Err((field_suffix, bad_value, reason))` on the first invariant violation.
pub(crate) fn validate_identity_wake_fields(
    wake_command: &[String],
    wake_cooldown_seconds: u64,
    wake_timeout_seconds: u64,
    wake_working_dir: Option<&std::path::Path>,
) -> Result<(), (String, String, String)> {
    if let Some(argv0) = wake_command.first()
        && argv0.trim().is_empty()
    {
        return Err((
            "wake_command[0]".to_owned(),
            argv0.clone(),
            "must not be empty or whitespace-only".to_owned(),
        ));
    }
    for (idx, arg) in wake_command.iter().enumerate() {
        if arg.contains('\0') {
            return Err((
                format!("wake_command[{idx}]"),
                arg.replace('\0', "\\0"),
                "must not contain NUL bytes".to_owned(),
            ));
        }
    }
    if wake_cooldown_seconds == 0 {
        return Err((
            "wake_cooldown_seconds".to_owned(),
            "0".to_owned(),
            "must be >= 1".to_owned(),
        ));
    }
    if wake_cooldown_seconds > MAX_WAKE_COOLDOWN_SECONDS {
        return Err((
            "wake_cooldown_seconds".to_owned(),
            wake_cooldown_seconds.to_string(),
            format!("must be <= {MAX_WAKE_COOLDOWN_SECONDS}"),
        ));
    }
    if wake_timeout_seconds == 0 {
        return Err((
            "wake_timeout_seconds".to_owned(),
            "0".to_owned(),
            "must be >= 1".to_owned(),
        ));
    }
    if wake_timeout_seconds > MAX_WAKE_TIMEOUT_SECONDS {
        return Err((
            "wake_timeout_seconds".to_owned(),
            wake_timeout_seconds.to_string(),
            format!("must be <= {MAX_WAKE_TIMEOUT_SECONDS}"),
        ));
    }
    if let Some(working_dir) = wake_working_dir {
        if working_dir.as_os_str().is_empty()
            || working_dir
                .to_str()
                .is_some_and(|raw| raw.trim().is_empty())
        {
            return Err((
                "wake_working_dir".to_owned(),
                working_dir.display().to_string(),
                "must not be empty".to_owned(),
            ));
        }
        if working_dir.as_os_str().as_encoded_bytes().contains(&0) {
            return Err((
                "wake_working_dir".to_owned(),
                working_dir.display().to_string().replace('\0', "\\0"),
                "must not contain NUL bytes".to_owned(),
            ));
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
        if parsed.as_str() == BROKER_SYSTEM_SESSION_ID {
            return Err(invalid_value(
                &prefix,
                raw_id.clone(),
                format!(
                    "session ID \"{BROKER_SYSTEM_SESSION_ID}\" is reserved for broker system notifications"
                ),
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

        if let Err((field, value, reason)) = validate_identity_wake_fields(
            &identity.wake_command,
            identity.wake_cooldown_seconds,
            identity.wake_timeout_seconds,
            identity.wake_working_dir.as_deref(),
        ) {
            return Err(invalid_value(format!("{prefix}.{field}"), value, reason));
        }
    }
    Ok(())
}

fn validate_external_plugin_values(
    ext: &ExternalPluginConfig,
    prefix: &str,
) -> Result<(), ConfigError> {
    if ext.command.trim().is_empty() {
        return Err(invalid_value(
            format!("{prefix}.command"),
            ext.command.clone(),
            "must not be empty",
        ));
    }
    if ext.timeout_ms == Some(0) {
        return Err(invalid_value(
            format!("{prefix}.timeout_ms"),
            "0",
            "must be >= 1",
        ));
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
