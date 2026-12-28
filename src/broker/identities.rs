//! Pre-provisioned permanent bot identity resolution from environment variables or secret files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::config::{StaticIdentityConfig, validate_identity_wake_fields};
use crate::core::{
    BROKER_SYSTEM_SESSION_ID, DomainError, SessionId, SessionSecret, StaticIdentityPolicy,
    normalize_optional_text, validate_role_name,
};

use super::wake::ResolvedWakeConfig;

/// Startup-resolved permanent bot identity held in memory by [`super::BrokerService`].
///
/// `Debug` redacts the configured secret through [`SessionSecret`]'s redacted implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedStaticIdentity {
    pub secret: SessionSecret,
    /// Optional environment variable name that supplied `secret` (never the secret value itself).
    pub secret_env: Option<String>,
    pub allow_takeover: bool,
    pub description: Option<String>,
    pub roles: BTreeSet<String>,
    pub wake: Option<ResolvedWakeConfig>,
}

impl ResolvedStaticIdentity {
    /// Projects this resolved identity into the pure registration policy enforced by the core.
    #[must_use]
    pub fn policy(&self) -> StaticIdentityPolicy {
        StaticIdentityPolicy {
            secret: self.secret.clone(),
            allow_takeover: self.allow_takeover,
            dormant_seed: false,
        }
    }

    /// Projects this resolved identity into a cold-start dormant-seed policy (epoch `0`) used
    /// when a direct send wakes an unregistered identity configured with `wake_command`.
    #[must_use]
    pub fn dormant_seed_policy(&self) -> StaticIdentityPolicy {
        StaticIdentityPolicy {
            secret: self.secret.clone(),
            allow_takeover: self.allow_takeover,
            dormant_seed: true,
        }
    }
}

/// Typed startup error returned when resolving configured `sessions.identities`.
///
/// Error messages never include raw secret values.
#[derive(Debug, thiserror::Error)]
pub enum StaticIdentityResolutionError {
    #[error("static identity {session_id:?} has invalid session_id: {reason}")]
    InvalidSessionId { session_id: String, reason: String },
    #[error(
        "static identity {session_id:?} must specify exactly one of `secret_env` or `secret_file`"
    )]
    InvalidSecretSource { session_id: String },
    #[error("static identity {session_id:?} references missing environment variable {env_var:?}")]
    MissingEnvVar { session_id: String, env_var: String },
    #[error("static identity {session_id:?} failed to read secret file {path}: {source}")]
    SecretFileIo {
        session_id: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "static identity {session_id:?} resolved an invalid secret from {source_desc}: {source}"
    )]
    InvalidSecret {
        session_id: String,
        source_desc: String,
        #[source]
        source: DomainError,
    },
    #[error("static identity {session_id:?} has invalid role {role:?}: {reason}")]
    InvalidRole {
        session_id: String,
        role: String,
        reason: &'static str,
    },
    #[error("static identity {session_id:?} has invalid wake configuration: {reason}")]
    InvalidWakeConfig { session_id: String, reason: String },
}

/// Pure secret-resolution helper for `sessions.identities` using injectable environment
/// and file readers so unit tests run without process environment or filesystem mutation.
pub fn resolve_static_identities_with<EnvFn, FileFn>(
    configured: &BTreeMap<String, StaticIdentityConfig>,
    home_dir: Option<&Path>,
    read_env: EnvFn,
    read_file: FileFn,
) -> Result<BTreeMap<SessionId, ResolvedStaticIdentity>, StaticIdentityResolutionError>
where
    EnvFn: Fn(&str) -> Option<String>,
    FileFn: Fn(&Path) -> Result<String, std::io::Error>,
{
    configured
        .iter()
        .map(|(raw_id, entry)| {
            let session_id = parse_identity_key(raw_id)?;
            let secret = resolve_entry_secret(raw_id, entry, home_dir, &read_env, &read_file)?;
            let description = normalize_optional_text(entry.description.as_deref());
            let roles = entry
                .roles
                .iter()
                .map(|role| {
                    validate_role_name(role)
                        .map(|()| role.clone())
                        .map_err(|reason| StaticIdentityResolutionError::InvalidRole {
                            session_id: raw_id.clone(),
                            role: role.clone(),
                            reason,
                        })
                })
                .collect::<Result<BTreeSet<String>, _>>()?;
            let wake = resolve_entry_wake(raw_id, entry, home_dir)?;
            Ok((
                session_id,
                ResolvedStaticIdentity {
                    secret,
                    secret_env: entry.secret_env.clone(),
                    allow_takeover: entry.allow_takeover,
                    description,
                    roles,
                    wake,
                },
            ))
        })
        .collect()
}

/// Resolves all configured `sessions.identities` from the live process environment
/// and filesystem at broker startup.
pub fn resolve_static_identities(
    configured: &BTreeMap<String, StaticIdentityConfig>,
    home_dir: Option<&Path>,
) -> Result<BTreeMap<SessionId, ResolvedStaticIdentity>, StaticIdentityResolutionError> {
    resolve_static_identities_with(
        configured,
        home_dir,
        |var| std::env::var(var).ok(),
        |path| std::fs::read_to_string(path),
    )
}

fn parse_identity_key(raw_id: &str) -> Result<SessionId, StaticIdentityResolutionError> {
    let parsed = SessionId::parse(raw_id).map_err(|err| {
        StaticIdentityResolutionError::InvalidSessionId {
            session_id: raw_id.to_owned(),
            reason: err.to_string(),
        }
    })?;
    if parsed.as_str() != raw_id {
        return Err(StaticIdentityResolutionError::InvalidSessionId {
            session_id: raw_id.to_owned(),
            reason: "session_id key must not have leading or trailing whitespace".to_owned(),
        });
    }
    if parsed.as_str() == BROKER_SYSTEM_SESSION_ID {
        return Err(StaticIdentityResolutionError::InvalidSessionId {
            session_id: raw_id.to_owned(),
            reason: format!(
                "session ID \"{BROKER_SYSTEM_SESSION_ID}\" is reserved for broker system notifications"
            ),
        });
    }
    Ok(parsed)
}

fn resolve_entry_secret<EnvFn, FileFn>(
    raw_id: &str,
    entry: &StaticIdentityConfig,
    home_dir: Option<&Path>,
    read_env: &EnvFn,
    read_file: &FileFn,
) -> Result<SessionSecret, StaticIdentityResolutionError>
where
    EnvFn: Fn(&str) -> Option<String>,
    FileFn: Fn(&Path) -> Result<String, std::io::Error>,
{
    match (&entry.secret_env, &entry.secret_file) {
        (Some(env_var), None) => {
            if env_var.trim().is_empty() {
                return Err(StaticIdentityResolutionError::InvalidSecretSource {
                    session_id: raw_id.to_owned(),
                });
            }
            let raw_secret =
                read_env(env_var).ok_or_else(|| StaticIdentityResolutionError::MissingEnvVar {
                    session_id: raw_id.to_owned(),
                    env_var: env_var.clone(),
                })?;
            SessionSecret::parse(raw_secret.trim()).map_err(|source| {
                StaticIdentityResolutionError::InvalidSecret {
                    session_id: raw_id.to_owned(),
                    source_desc: format!("env var {env_var:?}"),
                    source,
                }
            })
        }
        (None, Some(path)) => {
            if path.as_os_str().is_empty() || path.to_str().is_some_and(|raw| raw.trim().is_empty())
            {
                return Err(StaticIdentityResolutionError::InvalidSecretSource {
                    session_id: raw_id.to_owned(),
                });
            }
            let resolved_path = resolve_secret_file_path(path, home_dir);
            let raw_secret = read_file(&resolved_path).map_err(|source| {
                StaticIdentityResolutionError::SecretFileIo {
                    session_id: raw_id.to_owned(),
                    path: resolved_path.clone(),
                    source,
                }
            })?;
            SessionSecret::parse(raw_secret.trim()).map_err(|source| {
                StaticIdentityResolutionError::InvalidSecret {
                    session_id: raw_id.to_owned(),
                    source_desc: format!("secret file {}", resolved_path.display()),
                    source,
                }
            })
        }
        (None, None) | (Some(_), Some(_)) => {
            Err(StaticIdentityResolutionError::InvalidSecretSource {
                session_id: raw_id.to_owned(),
            })
        }
    }
}

fn resolve_secret_file_path(path: &Path, home_dir: Option<&Path>) -> PathBuf {
    path.to_str().map_or_else(
        || path.to_path_buf(),
        |raw| cli_plugin_config::expand_tilde(raw, home_dir),
    )
}

fn resolve_entry_wake(
    raw_id: &str,
    entry: &StaticIdentityConfig,
    home_dir: Option<&Path>,
) -> Result<Option<ResolvedWakeConfig>, StaticIdentityResolutionError> {
    if let Err((field, _, reason)) = validate_identity_wake_fields(
        &entry.wake_command,
        entry.wake_cooldown_seconds,
        entry.wake_timeout_seconds,
        entry.wake_working_dir.as_deref(),
    ) {
        return Err(StaticIdentityResolutionError::InvalidWakeConfig {
            session_id: raw_id.to_owned(),
            reason: format!("{field}: {reason}"),
        });
    }

    if entry.wake_command.is_empty() {
        return Ok(None);
    }

    let working_dir = entry
        .wake_working_dir
        .as_deref()
        .map(|path| resolve_secret_file_path(path, home_dir));

    Ok(Some(ResolvedWakeConfig {
        command: entry.wake_command.clone(),
        cooldown_seconds: entry.wake_cooldown_seconds,
        timeout_seconds: entry.wake_timeout_seconds,
        working_dir,
    }))
}
