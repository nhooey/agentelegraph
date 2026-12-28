//! Effective configuration value invariant validation.

use std::net::IpAddr;

use url::Url;

use crate::core::{
    BROKER_SYSTEM_SESSION_ID, MAX_ACK_TIMEOUT_SECONDS, NodeId, SessionId, validate_policy_selector,
    validate_role_name,
};

use super::model::{
    AppConfig, ConfigError, ConfigParseError, ExternalPluginConfig, FederationConfig,
    FederationMode, MAX_FEDERATION_BACKOFF_MS, MAX_FEDERATION_CONCURRENT_PEERS,
    MAX_FEDERATION_RELAY_PULL_INTERVAL_SECONDS, MAX_FEDERATION_REQUEST_TIMEOUT_MS,
    MAX_WAKE_COOLDOWN_SECONDS, MAX_WAKE_TIMEOUT_SECONDS, MIN_UNREAD_ALERT_POLL_INTERVAL_MS,
    MultiplexerPluginConfig, NodeConfig, PolicyConfig, ServerConfig, StaticIdentityConfig,
    StorageBackendConfig,
};
use super::secret_source::{SecretSource, SecretSourceValidationError};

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
    validate_federation_config(&config.node, &config.federation)?;
    Ok(())
}

/// Reserved top-level HTTP route prefixes mounted on the broker Axum router.
const RESERVED_MCP_PATH_PREFIXES: &[&str] = &[
    "healthz",
    "query",
    "sessions",
    "messages",
    "waiters",
    "federation",
];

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

    validate_secret_source(
        &SecretSourceKeys {
            parent_key: "server",
            parent_value: "admin_token_env + admin_token_file",
            env_field: "admin_token_env",
            file_field: "admin_token_file",
            required: false,
        },
        server.admin_token_env.as_deref(),
        server.admin_token_file.as_deref(),
    )?;

    Ok(())
}

struct SecretSourceKeys<'a> {
    parent_key: &'a str,
    parent_value: &'a str,
    env_field: &'a str,
    file_field: &'a str,
    required: bool,
}

fn validate_secret_source(
    keys: &SecretSourceKeys<'_>,
    env_var: Option<&str>,
    file_path: Option<&std::path::Path>,
) -> Result<(), ConfigError> {
    let result = if keys.required {
        SecretSource::from_required_pair(env_var, file_path).map(Some)
    } else {
        SecretSource::from_optional_pair(env_var, file_path)
    };
    match result {
        Ok(_) => Ok(()),
        Err(err) => Err(map_secret_source_validation_error(keys, err)),
    }
}

fn map_secret_source_validation_error(
    keys: &SecretSourceKeys<'_>,
    err: SecretSourceValidationError,
) -> ConfigError {
    match err {
        SecretSourceValidationError::Missing => invalid_value(
            keys.parent_key,
            keys.parent_value,
            format!(
                "must specify exactly one of `{}` or `{}`",
                keys.env_field, keys.file_field
            ),
        ),
        SecretSourceValidationError::Conflicting => {
            let quantifier = if keys.required { "only" } else { "at most" };
            invalid_value(
                keys.parent_key,
                keys.parent_value,
                format!(
                    "must specify {quantifier} one of `{}` or `{}`, not both",
                    keys.env_field, keys.file_field
                ),
            )
        }
        SecretSourceValidationError::EmptyEnvVar { value } => invalid_value(
            format!("{}.{}", keys.parent_key, keys.env_field),
            value,
            "must not be empty",
        ),
        SecretSourceValidationError::NulInEnvVar { sanitized_value } => invalid_value(
            format!("{}.{}", keys.parent_key, keys.env_field),
            sanitized_value,
            "must not contain NUL bytes",
        ),
        SecretSourceValidationError::InvalidEnvVarName { value } => invalid_value(
            format!("{}.{}", keys.parent_key, keys.env_field),
            value,
            "must be a valid environment variable name",
        ),
        SecretSourceValidationError::EmptyFilePath { value } => invalid_value(
            format!("{}.{}", keys.parent_key, keys.file_field),
            value,
            "must not be empty",
        ),
        SecretSourceValidationError::NulInFilePath { sanitized_value } => invalid_value(
            format!("{}.{}", keys.parent_key, keys.file_field),
            sanitized_value,
            "must not contain NUL bytes",
        ),
    }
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

        validate_secret_source(
            &SecretSourceKeys {
                parent_key: &prefix,
                parent_value: raw_id,
                env_field: "secret_env",
                file_field: "secret_file",
                required: true,
            },
            identity.secret_env.as_deref(),
            identity.secret_file.as_deref(),
        )?;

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

/// Typed validation error returned when parsing a federation peer base endpoint URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeerUrlValidationError {
    Empty,
    WhitespaceOrControl {
        value: String,
    },
    Parse {
        value: String,
        source: url::ParseError,
    },
    InvalidScheme {
        value: String,
        scheme: String,
    },
    CannotBeABase {
        value: String,
    },
    MissingHost {
        value: String,
    },
    EmbeddedCredentials {
        redacted: String,
    },
    HasQuery {
        value: String,
    },
    HasFragment {
        value: String,
    },
}

impl PeerUrlValidationError {
    /// Returns a credential-safe display value suitable for diagnostics and error fields.
    #[must_use]
    pub(crate) fn safe_value(&self) -> String {
        match self {
            Self::Empty => String::new(),
            Self::WhitespaceOrControl { value }
            | Self::Parse { value, .. }
            | Self::InvalidScheme { value, .. }
            | Self::CannotBeABase { value }
            | Self::MissingHost { value }
            | Self::HasQuery { value }
            | Self::HasFragment { value } => value.clone(),
            Self::EmbeddedCredentials { redacted } => redacted.clone(),
        }
    }

    /// Returns a concise human-readable explanation of why the peer URL was rejected.
    #[must_use]
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Empty => "must not be empty".to_owned(),
            Self::WhitespaceOrControl { .. } => {
                "must not contain whitespace or control characters".to_owned()
            }
            Self::Parse { source, .. } => format!("must be a valid http:// or https:// URL ({source})"),
            Self::InvalidScheme { scheme, .. } => {
                format!("unsupported URL scheme {scheme:?}; must use http or https")
            }
            Self::CannotBeABase { .. } => {
                "must be a hierarchical http:// or https:// base URL".to_owned()
            }
            Self::MissingHost { .. } => "must include a non-empty host".to_owned(),
            Self::EmbeddedCredentials { .. } => {
                "must not contain embedded username or password credentials (use secret_env or secret_file instead)".to_owned()
            }
            Self::HasQuery { .. } => "base peer URL must not include a query string".to_owned(),
            Self::HasFragment { .. } => "base peer URL must not include a fragment".to_owned(),
        }
    }

    /// Returns the underlying [`url::ParseError`] when URL syntax parsing failed.
    #[must_use]
    pub(crate) const fn parse_source(&self) -> Option<url::ParseError> {
        match self {
            Self::Parse { source, .. } => Some(*source),
            Self::Empty
            | Self::WhitespaceOrControl { .. }
            | Self::InvalidScheme { .. }
            | Self::CannotBeABase { .. }
            | Self::MissingHost { .. }
            | Self::EmbeddedCredentials { .. }
            | Self::HasQuery { .. }
            | Self::HasFragment { .. } => None,
        }
    }
}

fn redact_url_userinfo(url: &Url) -> String {
    let mut redacted = url.clone();
    let _ = redacted.set_username("redacted");
    if redacted.password().is_some() {
        let _ = redacted.set_password(Some("redacted"));
    }
    redacted.into()
}

fn sanitize_raw_url_for_error(raw: &str) -> String {
    let trimmed_offset = raw.len() - raw.trim_start().len();
    let trimmed = &raw[trimmed_offset..];

    let authority_rel_start = if let Some(colon_idx) = trimmed.find(':')
        && !trimmed[..colon_idx].contains(['/', '?', '#', '\\'])
        && trimmed
            .as_bytes()
            .get(colon_idx + 1)
            .is_some_and(|&b| b == b'/' || b == b'\\')
    {
        let after_colon = colon_idx + 1;
        let slashes = trimmed[after_colon..]
            .bytes()
            .take_while(|&b| b == b'/' || b == b'\\')
            .count();
        after_colon + slashes
    } else {
        0
    };

    let authority_start = trimmed_offset + authority_rel_start;
    let rest = &raw[authority_start..];
    let authority_len = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let authority = &rest[..authority_len];

    let redacted = match authority.rfind('@') {
        Some(at_idx) => format!(
            "{}redacted{}",
            &raw[..authority_start],
            &raw[authority_start + at_idx..]
        ),
        None => raw.to_owned(),
    };
    redacted.replace('\0', "\\0")
}

fn sanitize_parsed_url_for_error(raw: &str, url: &Url) -> String {
    if !url.cannot_be_a_base() && (!url.username().is_empty() || url.password().is_some()) {
        return redact_url_userinfo(url);
    }
    sanitize_raw_url_for_error(raw)
}

/// Validates and parses a base `http://` or `https://` federation peer URL.
///
/// Rejects empty strings, whitespace/control characters, non-HTTP(S) schemes, non-hierarchical
/// URLs, missing hosts, embedded userinfo credentials (redacted on all error paths), query
/// strings, and fragments.
pub(crate) fn parse_peer_url(raw: &str) -> Result<Url, PeerUrlValidationError> {
    if raw.trim().is_empty() {
        return Err(PeerUrlValidationError::Empty);
    }
    if raw.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err(PeerUrlValidationError::WhitespaceOrControl {
            value: sanitize_raw_url_for_error(raw),
        });
    }
    let url = Url::parse(raw).map_err(|source| PeerUrlValidationError::Parse {
        value: sanitize_raw_url_for_error(raw),
        source,
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(PeerUrlValidationError::InvalidScheme {
            value: sanitize_parsed_url_for_error(raw, &url),
            scheme: url.scheme().to_owned(),
        });
    }
    if url.cannot_be_a_base() {
        return Err(PeerUrlValidationError::CannotBeABase {
            value: sanitize_parsed_url_for_error(raw, &url),
        });
    }
    let Some((_, authority_and_rest)) = raw.split_once("://") else {
        return Err(PeerUrlValidationError::CannotBeABase {
            value: sanitize_parsed_url_for_error(raw, &url),
        });
    };
    if authority_and_rest.starts_with('/') || authority_and_rest.starts_with('\\') {
        return Err(PeerUrlValidationError::MissingHost {
            value: sanitize_parsed_url_for_error(raw, &url),
        });
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(PeerUrlValidationError::MissingHost {
            value: sanitize_parsed_url_for_error(raw, &url),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(PeerUrlValidationError::EmbeddedCredentials {
            redacted: redact_url_userinfo(&url),
        });
    }
    if url.query().is_some() {
        return Err(PeerUrlValidationError::HasQuery {
            value: sanitize_parsed_url_for_error(raw, &url),
        });
    }
    if url.fragment().is_some() {
        return Err(PeerUrlValidationError::HasFragment {
            value: sanitize_parsed_url_for_error(raw, &url),
        });
    }
    Ok(url)
}

/// Shared pure bounds validation for numeric `federation.*` settings, reused by both config
/// validation and startup federation resolution.
///
/// Returns `Err((field_name, value, reason))` on the first invariant violation.
pub(crate) fn validate_federation_settings(
    federation: &FederationConfig,
) -> Result<(), (&'static str, String, String)> {
    let bounds: [(&'static str, u64, u64); 5] = [
        (
            "max_concurrent_peers",
            u64::try_from(federation.max_concurrent_peers).unwrap_or(u64::MAX),
            u64::try_from(MAX_FEDERATION_CONCURRENT_PEERS).unwrap_or(u64::MAX),
        ),
        (
            "request_timeout_ms",
            federation.request_timeout_ms,
            MAX_FEDERATION_REQUEST_TIMEOUT_MS,
        ),
        (
            "initial_backoff_ms",
            federation.initial_backoff_ms,
            MAX_FEDERATION_BACKOFF_MS,
        ),
        (
            "max_backoff_ms",
            federation.max_backoff_ms,
            MAX_FEDERATION_BACKOFF_MS,
        ),
        (
            "relay_pull_interval_seconds",
            federation.relay_pull_interval_seconds,
            MAX_FEDERATION_RELAY_PULL_INTERVAL_SECONDS,
        ),
    ];

    for (field, value, max) in bounds {
        if value == 0 {
            return Err((field, "0".to_owned(), "must be >= 1".to_owned()));
        }
        if value > max {
            return Err((field, value.to_string(), format!("must be <= {max}")));
        }
    }
    if federation.max_backoff_ms < federation.initial_backoff_ms {
        return Err((
            "max_backoff_ms",
            federation.max_backoff_ms.to_string(),
            "must be >= federation.initial_backoff_ms".to_owned(),
        ));
    }
    Ok(())
}

/// Shared pure validation for a `federation.peers.<id>.via` or `federation.default_relay` alias,
/// reused by both config validation and startup federation resolution.
///
/// Ensures the alias is non-empty, not self-referential, not equal to `local_node`, present in
/// `federation.peers`, marked `trusted_relay: true`, and directly reachable (`via: None`).
pub(crate) fn validate_federation_relay_alias(
    federation: &FederationConfig,
    local_node: Option<&NodeId>,
    owner_peer: Option<&str>,
    relay_alias: &str,
) -> Result<NodeId, String> {
    if relay_alias.trim().is_empty() {
        return Err("must not be empty".to_owned());
    }
    if owner_peer == Some(relay_alias) {
        return Err("peer cannot route via itself".to_owned());
    }
    if local_node.is_some_and(|local| local.as_str() == relay_alias) {
        return Err("must not reference local node.id".to_owned());
    }
    let Some(target) = federation.peers.get(relay_alias) else {
        return Err(unknown_alias_reason(
            "federation.peers",
            federation.peers.keys(),
        ));
    };
    if !target.trusted_relay {
        return Err(format!(
            "referenced peer {relay_alias:?} must have trusted_relay: true"
        ));
    }
    if target.via.is_some() {
        return Err(format!(
            "referenced relay peer {relay_alias:?} must be directly reachable (cannot declare `via`)"
        ));
    }
    NodeId::parse(relay_alias).map_err(|err| err.to_string())
}

fn validate_relay_reference(
    federation: &FederationConfig,
    local_node: Option<&NodeId>,
    owner_peer: Option<&str>,
    key: String,
    relay_alias: &str,
) -> Result<(), ConfigError> {
    validate_federation_relay_alias(federation, local_node, owner_peer, relay_alias)
        .map(|_| ())
        .map_err(|reason| invalid_value(key, relay_alias, reason))
}

fn validate_federation_config(
    node: &NodeConfig,
    federation: &FederationConfig,
) -> Result<(), ConfigError> {
    let local_node = match &node.id {
        Some(raw_id) => Some(
            NodeId::parse(raw_id)
                .map_err(|err| invalid_value("node.id", raw_id.clone(), err.to_string()))?,
        ),
        None => None,
    };

    if matches!(
        federation.mode,
        FederationMode::Peer | FederationMode::Relay
    ) && local_node.is_none()
    {
        return Err(invalid_value(
            "node.id",
            "null",
            format!(
                "must be set to a valid node_id when federation.mode is \"{}\"",
                federation.mode
            ),
        ));
    }

    if let Err((field, value, reason)) = validate_federation_settings(federation) {
        return Err(invalid_value(format!("federation.{field}"), value, reason));
    }

    for (raw_peer_id, peer) in &federation.peers {
        let prefix = format!("federation.peers.{raw_peer_id}");
        let peer_id = NodeId::parse(raw_peer_id)
            .map_err(|err| invalid_value(&prefix, raw_peer_id.clone(), err.to_string()))?;
        if local_node.as_ref() == Some(&peer_id) {
            return Err(invalid_value(
                &prefix,
                raw_peer_id.clone(),
                "peer node_id must not equal local node.id",
            ));
        }

        if let Err(err) = parse_peer_url(&peer.url) {
            return Err(ConfigError::InvalidValue {
                key: format!("{prefix}.url"),
                value: err.safe_value(),
                reason: err.reason(),
                source: err.parse_source().map(ConfigParseError::Url),
            });
        }

        validate_secret_source(
            &SecretSourceKeys {
                parent_key: &prefix,
                parent_value: raw_peer_id,
                env_field: "secret_env",
                file_field: "secret_file",
                required: true,
            },
            peer.secret_env.as_deref(),
            peer.secret_file.as_deref(),
        )?;

        if !peer.trusted_relay && !peer.relay_for_nodes.is_empty() {
            return Err(invalid_value(
                format!("{prefix}.relay_for_nodes"),
                peer.relay_for_nodes.join(", "),
                "relay_for_nodes is only allowed when trusted_relay is true",
            ));
        }

        for (idx, origin_node) in peer.relay_for_nodes.iter().enumerate() {
            if let Err(err) = NodeId::parse(origin_node) {
                return Err(invalid_value(
                    format!("{prefix}.relay_for_nodes[{idx}]"),
                    origin_node.clone(),
                    err.to_string(),
                ));
            }
        }

        if let Some(via_alias) = &peer.via {
            validate_relay_reference(
                federation,
                local_node.as_ref(),
                Some(raw_peer_id.as_str()),
                format!("{prefix}.via"),
                via_alias,
            )?;
        }
    }

    if let Some(default_relay) = &federation.default_relay {
        validate_relay_reference(
            federation,
            local_node.as_ref(),
            None,
            "federation.default_relay".to_owned(),
            default_relay,
        )?;
    }

    Ok(())
}
